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

fn extends_lines(prev: &str, src: &str) -> bool {
    !prev.is_empty()
        && src.starts_with(prev)
        && matches!(src.as_bytes().get(prev.len()), Some(b'\n' | b'\r'))
}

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
    /// The source the last good drawing drew.
    good_src: Option<Box<str>>,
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
            + self.memory.as_ref().map_or(0, |m| m.heap_bytes());
    }
}

/// What the first look at a fence this frame asked for.
enum Step {
    /// The same complete lines.
    Reuse(Result<Rc<Scene>, MermaidError>, bool),
    /// New complete lines: hold them to `prev`'s layouts when the source only appended, or lay
    /// them out afresh (already cached by [`growing_built`]) when this fence is new or rewritten.
    Build {
        prev: Option<Option<Rc<SteadyMemory>>>,
        good_memory: Option<Rc<SteadyMemory>>,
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
        while self.slots.len() >= FENCE_LEN {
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
            bytes: std::mem::size_of::<Slot>(),
            used,
            commit: now,
        });
        self.sync_gauge();
        (self.slots.len() - 1, true)
    }

    fn step(&mut self, i: usize, src: &str, created: bool) -> Step {
        let slot = &self.slots[i];
        if created {
            // Drawn for the first time this frame: nothing to compare against.
            return Step::Build {
                prev: None,
                good_memory: None,
                good_src: None,
                last_good: None,
            };
        }
        if *slot.src == *src {
            return Step::Reuse(slot.result.clone(), slot.held);
        }
        let append = extends_lines(&slot.src, src);
        Step::Build {
            prev: append.then(|| slot.memory.clone()),
            good_memory: slot.memory.clone(),
            good_src: slot.good_src.clone(),
            last_good: slot.result.as_ref().ok().cloned(),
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
        if self.slots.is_empty() {
            self.slots.shrink_to_fit();
        } else {
            let cap = self.slots.len().saturating_mul(2).min(FENCE_LEN);
            if self.slots.capacity() > cap {
                self.slots.shrink_to(cap);
            }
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
    rune::runtime_slot_with_trim(
        Fences::default,
        Some(Fences::trim_unused_at),
        Some(Fences::trim_unused_at),
    )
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
    let src = src.trim_end_matches(['\r', '\n']);
    let font_epoch = rune::text::font_epoch();
    let web_gen = crate::web_state::web_module_generation();
    let (prev, good_memory, good_src, last_good) = {
        let slot = fences_slot();
        let mut fences = slot.borrow_mut();
        let (i, created) = fences.touch(id, style, hover, font_epoch, web_gen);
        match fences.step(i, src, created) {
            Step::Reuse(result, held) => return (result, held),
            Step::Build {
                prev,
                good_memory,
                good_src,
                last_good,
            } => (prev, good_memory, good_src, last_good),
        }
    };

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if !crate::wasm_host::is_ready() || crate::wasm_host::is_worker_mode() {
        use crate::header::{HeaderKind, classify_header};
        use crate::wasm_host::SceneDispatch;
        use crate::web_state::JobKey;

        let diagram_hint = match classify_header(src) {
            HeaderKind::Empty => {
                return store_fence_outcome(
                    id,
                    src,
                    style,
                    hover,
                    font_epoch,
                    web_gen,
                    Err(MermaidError::Empty),
                    None,
                    None,
                    None,
                    None,
                );
            }
            HeaderKind::Unsupported(header) => {
                return store_fence_outcome(
                    id,
                    src,
                    style,
                    hover,
                    font_epoch,
                    web_gen,
                    Err(MermaidError::UnsupportedDiagram {
                        header: header.to_owned(),
                    }),
                    None,
                    None,
                    None,
                    None,
                );
            }
            HeaderKind::Supported(name) => name,
        };
        let lookup = Lookup::with_epoch(src, style, hover, true, font_epoch);
        let reset_slot = prev.is_none();
        let prev_mem = prev.as_ref().and_then(|p| p.as_deref());
        match crate::wasm_host::render_scene_or_enqueue(
            JobKey::Fence(id),
            lookup.hash,
            src,
            style,
            hover,
            true,
            Some(id),
            reset_slot,
            prev_mem,
            font_epoch,
            web_gen,
            diagram_hint,
        ) {
            SceneDispatch::Pending => {
                if let Some(good) = last_good
                    && good_src.as_deref().is_some_and(|g| extends_lines(g, src))
                {
                    return (Ok(good), true);
                }
                return (Err(MermaidError::ModuleUnavailable), false);
            }
            SceneDispatch::Settled(res, next_mem) => {
                let built = (res.map(Rc::new), next_mem.map(Rc::new));
                cache_built(&lookup, &built);
                return store_fence_outcome(
                    id,
                    src,
                    style,
                    hover,
                    font_epoch,
                    web_gen,
                    built.0,
                    built.1,
                    good_memory,
                    good_src,
                    last_good,
                );
            }
        }
    }

    let pre = prev.is_some().then(|| Lookup::new(src, style, hover, true));
    let built = match prev {
        Some(prev) => build(src, style, hover, Some(prev)),
        None => growing_built(src, style, hover),
    };
    if let Some(pre) = &pre {
        cache_built(pre, &built);
    }
    #[cfg(test)]
    let built = match super::scenes::take_injected_failure() {
        Some(err) => (Err(err), None),
        None => built,
    };
    let (result, memory) = built;
    store_fence_outcome(
        id,
        src,
        style,
        hover,
        font_epoch,
        web_gen,
        result,
        memory,
        good_memory,
        good_src,
        last_good,
    )
}

fn store_fence_outcome(
    id: FenceId,
    src: &str,
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
    font_epoch: u64,
    web_gen: u64,
    result: Result<Rc<Scene>, MermaidError>,
    memory: Option<Rc<SteadyMemory>>,
    good_memory: Option<Rc<SteadyMemory>>,
    good_src: Option<Box<str>>,
    last_good: Option<Rc<Scene>>,
) -> (Result<Rc<Scene>, MermaidError>, bool) {
    let (result, held, memory, good_src) = match result {
        Ok(scene) => (Ok(scene), false, memory, Some(src.into())),
        Err(err) => match last_good {
            Some(good)
                if err.recoverable()
                    && good_src.as_deref().is_some_and(|g| extends_lines(g, src)) =>
            {
                (Ok(good), true, good_memory, good_src)
            }
            _ => (Err(err), false, None, None),
        },
    };
    // A build reads the app's fonts and the browser module it was given: tag the slot with what
    // they are now, as the scene cache does, and drop a build they moved under mid-way.
    let post_epoch = rune::text::font_epoch();
    let post_web = crate::web_state::web_module_generation();
    if settled_epoch(font_epoch, post_epoch).is_some() && post_web == web_gen {
        let slot = fences_slot();
        let mut fences = slot.borrow_mut();
        if let Some(i) = fences
            .slots
            .iter()
            .position(|s| s.matches(id, style, hover, font_epoch, web_gen))
        {
            fences.store(
                i,
                src,
                Kept {
                    result: result.clone(),
                    held,
                    memory,
                    good_src,
                },
                post_epoch,
                post_web,
            );
        }
    }
    (result, held)
}

/// Applies a settled off-thread Worker layout for streaming fence `id` onto its active slot.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn apply_async_fence_result(
    id: FenceId,
    src: &str,
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
    font_epoch: u64,
    module_gen: u64,
    result: Result<Scene, MermaidError>,
) {
    if matches!(result, Err(MermaidError::ModuleUnavailable)) {
        return;
    }
    let post_epoch = rune::text::font_epoch();
    let post_web = crate::web_state::web_module_generation();
    let Some(epoch) = settled_epoch(font_epoch, post_epoch) else {
        return;
    };
    if post_web != module_gen {
        return;
    }
    let built: (Result<Rc<Scene>, MermaidError>, Option<Rc<SteadyMemory>>) =
        (result.map(Rc::new), None);
    let lookup = Lookup::with_epoch(src, style, hover, true, epoch);
    cache_built(&lookup, &built);

    let slot = fences_slot();
    let mut fences = slot.borrow_mut();
    let Some(i) = fences.slots.iter().position(|s| {
        s.matches(id, style, hover, font_epoch, module_gen)
            || s.matches(id, style, hover, epoch, module_gen)
    }) else {
        return;
    };
    let (good_memory, good_src, last_good) = {
        let s = &fences.slots[i];
        (
            s.memory.clone(),
            s.good_src.clone(),
            s.result.as_ref().ok().cloned(),
        )
    };
    let (result, held, memory, good_src) = match built.0 {
        Ok(scene) => (Ok(scene), false, None, Some(src.into())),
        Err(err) => match last_good {
            Some(good)
                if err.recoverable()
                    && good_src.as_deref().is_some_and(|g| extends_lines(g, src)) =>
            {
                (Ok(good), true, good_memory, good_src)
            }
            _ => (Err(err), false, None, None),
        },
    };
    fences.store(
        i,
        src,
        Kept {
            result,
            held,
            memory,
            good_src,
        },
        epoch,
        post_web,
    );
}

/// Drops what fence `id` held: its closing line arrived, its stream ended, or it unmounted.
pub(crate) fn forget_fence(id: FenceId) {
    fences_slot().borrow_mut().forget(id);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    crate::wasm_host::forget_fence(id);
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
        let scene = first.expect("first drawing");
        assert!(!held);
        assert_eq!(
            scenes_slot().borrow().len(),
            2,
            "cold 2-line fence caches header prefix and built scene"
        );
        {
            let slot = fences_slot();
            let fences = slot.borrow();
            let s = &fences.slots[0];
            let want = std::mem::size_of::<Slot>()
                + s.src.len()
                + s.good_src.as_ref().map_or(0, |g| g.len())
                + scene_bytes(&scene)
                + s.memory.as_ref().map_or(0, |m| m.heap_bytes());
            assert_eq!(s.bytes, want, "slot bytes walk scene_bytes once");
        }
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
    fn a_one_line_open_fence_after_empty_partial_line_draws_when_completed() {
        reset();
        let style = DiagramStyle::neutral(true);
        let (empty, held) = growing_fence(id(), "", &style, None);
        assert_eq!(empty.err(), Some(MermaidError::Empty));
        assert!(!held);

        let (drawn, held) = growing_fence(id(), "flowchart TD; A --> B", &style, None);
        let scene =
            drawn.expect("completed 1-line diagram must render instead of freezing on Empty");
        assert!(!held);
        assert!(scene.pieces.iter().any(|p| p.key == "n:A"));
        assert!(scene.pieces.iter().any(|p| p.key == "n:B"));
    }

    #[test]
    fn crlf_and_trailing_newline_frontiers_reuse_without_rebuilding() {
        reset();
        let style = DiagramStyle::neutral(true);
        let base = "flowchart TD\r\n  A --> B";
        let (first, held) = growing_fence(id(), base, &style, None);
        assert!(first.is_ok() && !held);
        let builds = BUILDS.get();

        for same in [
            "flowchart TD\r\n  A --> B\r",
            "flowchart TD\r\n  A --> B\r\n",
            "flowchart TD\r\n  A --> B\n",
        ] {
            let (again, held) = growing_fence(id(), same, &style, None);
            assert!(again.is_ok() && !held);
        }
        assert_eq!(
            BUILDS.get(),
            builds,
            "CRLF trailing \\r / \\r\\n frontier variations reuse without rebuilding"
        );

        let grown = "flowchart TD\r\n  A --> B\r\n  B --> C\r\n";
        let (next, held) = growing_fence(id(), grown, &style, None);
        assert!(next.is_ok() && !held);
        assert_eq!(BUILDS.get(), builds + 1, "next CRLF line builds once");
    }

    #[test]
    fn a_mid_line_rewrite_rebuilds_cleanly_and_never_holds_stale_prefix_drawing() {
        reset();
        let style = DiagramStyle::neutral(true);
        let (first, held) = growing_fence(id(), "flowchart TD\n  A --> B", &style, None);
        let first = first.expect("initial A --> B");
        assert!(!held && first.pieces.iter().any(|p| p.key == "n:B"));

        let (rewritten, held) = growing_fence(id(), "flowchart TD\n  A --> B_other", &style, None);
        let rewritten = rewritten.expect("rewritten A --> B_other");
        assert!(!held);
        assert!(rewritten.pieces.iter().any(|p| p.key == "n:B_other"));
        assert!(!rewritten.pieces.iter().any(|p| p.key == "n:B"));

        // Reset to A --> B, then rewrite B -> B_other AND fail on a trailing line in one step:
        // "flowchart TD\n  A --> B" is a byte prefix of "flowchart TD\n  A --> B_other\n...",
        // NOT a line-boundary prefix, so the stale A --> B drawing must NOT be held.
        reset();
        let style = DiagramStyle::neutral(true).max_items(3);
        let (ab, held) = growing_fence(id(), "flowchart TD\n  A --> B", &style, None);
        assert!(ab.is_ok() && !held);
        let (failed_rewrite, held) = growing_fence(
            id(),
            "flowchart TD\n  A --> B_other\n  B_other --> C",
            &style,
            None,
        );
        assert!(
            failed_rewrite.is_err() && !held,
            "mid-line rewrite followed by a failing line must not hold stale A --> B"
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
        drop(growing_fence(
            id(),
            "flowchart TD\n  A --> B\n",
            &style,
            None,
        ));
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
        drop(growing_fence(
            id(),
            "flowchart TD\n  A --> B\n",
            &style,
            None,
        ));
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
    fn insertion_bounds_slots_by_lru_and_rest_sweeps_stale_slots() {
        reset();
        let style = DiagramStyle::neutral(true);
        let fence = |index: usize| FenceId {
            document: 1,
            index,
            offset: 0,
        };
        for i in 0..FENCE_LEN {
            drop(growing_fence(
                fence(i),
                "flowchart TD\n  A --> B\n",
                &style,
                None,
            ));
        }
        assert_eq!(fences_slot().borrow().count(), FENCE_LEN);

        // Touch fence(0) so fence(1) becomes the LRU slot, then insert 4 more distinct fences.
        drop(growing_fence(
            fence(0),
            "flowchart TD\n  A --> B\n",
            &style,
            None,
        ));
        for i in FENCE_LEN..(FENCE_LEN + 4) {
            drop(growing_fence(
                fence(i),
                "flowchart TD\n  A --> B\n",
                &style,
                None,
            ));
            assert!(
                fences_slot().borrow().count() <= FENCE_LEN,
                "insertion must stay bounded at <= FENCE_LEN"
            );
        }
        {
            let slot = fences_slot();
            let fences = slot.borrow();
            assert_eq!(fences.count(), FENCE_LEN);
            assert!(
                fences.slots.iter().any(|s| s.id == fence(0)),
                "recently touched fence(0) stays resident"
            );
            for evicted in 1..=4 {
                assert!(
                    fences.slots.iter().all(|s| s.id != fence(evicted)),
                    "LRU fence({evicted}) must be evicted on insertion"
                );
            }
        }

        // Idle rest / trim keeps fresh paused fences intact, sweeps > FENCE_STALE slots, and shrinks.
        {
            let slot = fences_slot();
            let mut fences = slot.borrow_mut();
            for s in &mut fences.slots {
                s.commit = if s.id == fence(0) { 100 } else { 1 };
            }
            fences.trim_unused_at(1 + FENCE_STALE + 1);
            assert_eq!(
                fences.count(),
                1,
                "fresh paused fence stays intact while stale ones sweep"
            );
            assert_eq!(fences.slots[0].id, fence(0));
            assert!(fences.slots.capacity() <= 2);
        }

        forget_fence(fence(0));
        {
            let slot = fences_slot();
            let mut fences = slot.borrow_mut();
            assert_eq!(fences.count(), 0);
            fences.trim_unused_at(1 + FENCE_STALE + 1);
            assert_eq!(fences.slots.capacity(), 0);
        }
    }
}
