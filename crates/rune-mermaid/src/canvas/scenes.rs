//! Built scenes, kept by source, style and hover, so a diagram rebuilt with nothing new costs a
//! lookup, and a diagram streaming in builds each line held to the one before.
//!
//! The cache keeps at most [`CACHE_LEN`] scenes and about [`CACHE_BYTES`], the least recently
//! used going first, and compares keys whole, so sources whose hashes collide never share a
//! scene. A streaming source drops the shorter strings of the line it is growing, so however
//! long a line runs it never pushes out the line before it, which each of its strings holds to.
//! At thread rest it keeps only what the last commit used.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::Color;

use super::{Op, Scene};
use crate::error::MermaidError;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::layout::steady;
use crate::steady_mem::SteadyMemory;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::try_scene;
use crate::{DiagramStyle, Hover};

static SCENES_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.mermaid.scenes");

/// Scenes kept at most.
pub(crate) const CACHE_LEN: usize = 24;
/// Estimated bytes of scenes kept, unless one scene alone is larger.
pub(crate) const CACHE_BYTES: usize = 4 << 20;
/// Commits an unused scene stays cached during sustained drawing before active eviction once
/// retained scenes exceed half of [`CACHE_BYTES`].
const STALE_COMMITS: u64 = 2048;

/// What a scene is kept by.
#[derive(Clone, Copy)]
pub(crate) struct Lookup<'a> {
    /// Narrows the search; [`Entry::is`] compares every field.
    pub(crate) hash: u64,
    pub(crate) src: &'a str,
    pub(crate) style: &'a DiagramStyle,
    pub(crate) hover: Option<(Hover, Color)>,
    pub(crate) growing: bool,
    /// Layout measures labels in the app's fonts.
    pub(crate) font_epoch: u64,
    /// Monotonic generation of browser `mermaid.wasm` readiness (`0` on native targets).
    pub(crate) web_gen: u64,
}

impl<'a> Lookup<'a> {
    pub(crate) fn new(
        src: &'a str,
        style: &'a DiagramStyle,
        hover: Option<(Hover, Color)>,
        growing: bool,
    ) -> Self {
        Self::with_epoch(src, style, hover, growing, rune::text::font_epoch())
    }

    pub(crate) fn with_epoch(
        src: &'a str,
        style: &'a DiagramStyle,
        hover: Option<(Hover, Color)>,
        growing: bool,
        font_epoch: u64,
    ) -> Self {
        let web_gen = crate::web_state::web_module_generation();
        Lookup {
            hash: hash_key(src, style, hover, growing, font_epoch, web_gen),
            src,
            style,
            hover,
            growing,
            font_epoch,
            web_gen,
        }
    }

    /// Hash of every key field except `style.max_width`, so rapid resizes of the same diagram
    /// coalesce into one in-flight plus one latest-width worker job instead of queuing every
    /// intermediate width.
    #[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn widthless_hash(&self) -> u64 {
        let style = DiagramStyle {
            max_width: 0.0,
            ..*self.style
        };
        hash_key(self.src, &style, self.hover, self.growing, self.font_epoch, self.web_gen)
    }

    /// Whether `self` and `other` match on every key field except `src`, `font_epoch`, and `web_gen`.
    fn same_but_source_and_epoch(&self, other: &Lookup<'_>) -> bool {
        self.growing == other.growing
            && self.hover == other.hover
            && same_style(self.style, other.style)
    }

    /// Whether `self` and `other` differ only in source.
    fn same_but_source(&self, other: &Lookup<'_>) -> bool {
        self.font_epoch == other.font_epoch
            && self.web_gen == other.web_gen
            && self.same_but_source_and_epoch(other)
    }
}

fn hash_key(
    src: &str,
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
    growing: bool,
    font_epoch: u64,
    web_gen: u64,
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    src.hash(&mut h);
    style.hash(&mut h);
    hover.hash(&mut h);
    growing.hash(&mut h);
    font_epoch.hash(&mut h);
    if web_gen != 0 {
        web_gen.hash(&mut h);
    }
    h.finish()
}

/// Equal on every [`DiagramStyle`] field except `max_width`; `min_scale` compares by bits.
fn same_style_except_width(a: &DiagramStyle, b: &DiagramStyle) -> bool {
    let rest = |s: &DiagramStyle| DiagramStyle {
        max_width: 0.0,
        min_scale: 0.0,
        ..*s
    };
    rest(a) == rest(b) && a.min_scale.to_bits() == b.min_scale.to_bits()
}

/// Equal exactly where [`DiagramStyle`]'s hash is: a NaN width matches itself, and the minimum
/// scale compares by bits.
pub(super) fn same_style(a: &DiagramStyle, b: &DiagramStyle) -> bool {
    let width = |w: f32| {
        if w == 0.0 {
            0
        } else if w.is_nan() {
            f32::NAN.to_bits()
        } else {
            w.to_bits()
        }
    };
    same_style_except_width(a, b) && width(a.max_width) == width(b.max_width)
}

struct Entry {
    hash: u64,
    src: Box<str>,
    style: DiagramStyle,
    hover: Option<(Hover, Color)>,
    growing: bool,
    font_epoch: u64,
    web_gen: u64,
    built: Built,
    bytes: usize,
    /// When it was last looked up or kept, in [`Cache::clock`] ticks.
    used: u64,
    /// The commit that last used it ([`rune::commit_generation`]).
    commit: u64,
}

impl Entry {
    fn key(&self) -> Lookup<'_> {
        Lookup {
            hash: self.hash,
            src: &self.src,
            style: &self.style,
            hover: self.hover,
            growing: self.growing,
            font_epoch: self.font_epoch,
            web_gen: self.web_gen,
        }
    }

    fn is(&self, k: &Lookup<'_>) -> bool {
        self.hash == k.hash && *self.src == *k.src && self.key().same_but_source(k)
    }

    /// Whether inserting `k` supersedes this entry (either exact same source or an outgrown
    /// shorter prefix on the same growing line, including entries from a superseded font epoch).
    fn superseded_by(&self, k: &Lookup<'_>) -> bool {
        if !self.key().same_but_source_and_epoch(k) {
            return false;
        }
        if *self.src == *k.src {
            return true;
        }
        k.growing
            && k.src.len() > self.src.len()
            && k.src.starts_with(&*self.src)
            && !k.src[self.src.len()..].contains('\n')
    }
}

pub(crate) struct Cache {
    entries: Vec<Entry>,
    bytes: usize,
    clock: u64,
    gauge: procwatch::Lease,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            bytes: 0,
            clock: 0,
            gauge: procwatch::Lease::empty(&SCENES_GAUGE),
        }
    }
}

impl Cache {
    #[inline]
    fn sync_gauge(&mut self) {
        self.gauge.set(self.bytes);
    }

    /// The scene kept for `k`, marked as just used.
    pub(crate) fn get(&mut self, k: &Lookup<'_>) -> Option<Built> {
        let e = self.entries.iter_mut().find(|e| e.is(k))?;
        self.clock += 1;
        e.used = self.clock;
        e.commit = rune::runtime_commit_generation();
        Some(e.built.clone())
    }

    /// The settled `Ok` scene matching `k` on every field except `style.max_width` whose width is
    /// closest to `k.style.max_width` (ties broken by most recently used), marked as just used so
    /// it stays warm while an off-thread resize layout is pending.
    #[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn get_nearest_width(&mut self, k: &Lookup<'_>) -> Option<Built> {
        let target = k.style.max_width;
        let dist = |w: f32| {
            if w.is_finite() && target.is_finite() {
                (w - target).abs()
            } else {
                f32::INFINITY
            }
        };
        let idx = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.built.0.is_ok()
                    && e.growing == k.growing
                    && e.hover == k.hover
                    && e.font_epoch == k.font_epoch
                    && e.web_gen == k.web_gen
                    && *e.src == *k.src
                    && same_style_except_width(&e.style, k.style)
            })
            .min_by(|(_, a), (_, b)| {
                dist(a.style.max_width)
                    .total_cmp(&dist(b.style.max_width))
                    .then_with(|| b.used.cmp(&a.used))
            })
            .map(|(i, _)| i)?;
        self.clock += 1;
        let e = &mut self.entries[idx];
        e.used = self.clock;
        e.commit = rune::runtime_commit_generation();
        Some(e.built.clone())
    }

    pub(crate) fn insert(&mut self, k: &Lookup<'_>, built: Built) {
        let bytes = built_bytes(k.src, &built);
        self.insert_sized(k, built, bytes);
    }

    /// Keeps `built` for `k`, estimated at `bytes`, making room for it.
    pub(crate) fn insert_sized(&mut self, k: &Lookup<'_>, built: Built, bytes: usize) {
        let now = rune::runtime_commit_generation();
        self.entries.retain(|e| !e.superseded_by(k));
        self.recount();
        if now > 0 && self.bytes > CACHE_BYTES / 2 {
            self.entries
                .retain(|e| e.commit == 0 || now.saturating_sub(e.commit) <= STALE_COMMITS);
            self.recount();
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= CACHE_LEN || self.bytes + bytes > CACHE_BYTES)
        {
            let oldest = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.used)
                .map(|(i, _)| i);
            if let Some(i) = oldest {
                let e = self.entries.swap_remove(i);
                self.bytes -= e.bytes;
            }
        }
        self.clock += 1;
        self.bytes += bytes;
        self.entries.push(Entry {
            hash: k.hash,
            src: k.src.into(),
            style: *k.style,
            hover: k.hover,
            growing: k.growing,
            font_epoch: k.font_epoch,
            web_gen: k.web_gen,
            built,
            bytes,
            used: self.clock,
            commit: now,
        });
        self.sync_gauge();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    /// Whether `k` has a scene kept, without marking it used.
    #[cfg(test)]
    pub(crate) fn contains(&self, k: &Lookup<'_>) -> bool {
        self.entries.iter().any(|e| e.is(k))
    }

    /// Drops what `now` (the runtime's last commit) didn't use, and the spare room.
    pub(crate) fn rest_at(&mut self, now: u64) {
        self.entries.retain(|e| now > 0 && e.commit == now);
        self.entries.shrink_to_fit();
        self.recount();
    }

    /// Sweeps scenes untouched for more than [`STALE_COMMITS`] commits relative to `now` and
    /// shrinks sparse backing storage while keeping recently used scenes warm.
    pub(crate) fn trim_unused_at(&mut self, now: u64) {
        if now > 0 {
            self.entries
                .retain(|e| e.commit == 0 || now.saturating_sub(e.commit) <= STALE_COMMITS);
        }
        if self.entries.is_empty() {
            if self.entries.capacity() > 0 {
                self.entries.shrink_to_fit();
            }
        } else {
            let cap = self.entries.len().saturating_mul(2).max(4);
            if self.entries.capacity() > cap.saturating_mul(2) {
                self.entries.shrink_to(cap);
            }
        }
        self.recount();
    }

    #[cfg(test)]
    fn rest(&mut self) {
        self.rest_at(rune::runtime_commit_generation());
    }

    fn recount(&mut self) {
        self.bytes = self.entries.iter().map(|e| e.bytes).sum();
        self.sync_gauge();
    }
}

fn points(op: &Op) -> &[[f32; 2]] {
    match op {
        Op::Fill(points, _) | Op::Stroke { points, .. } => points,
    }
}

/// About how many bytes a kept scene holds.
fn built_bytes(src: &str, built: &Built) -> usize {
    std::mem::size_of::<Entry>()
        + src.len()
        + built.0.as_ref().map_or(0, |s| scene_bytes(s))
        + built.1.as_ref().map_or(0, |m| m.heap_bytes())
}

/// About how many bytes `s` holds.
pub(super) fn scene_bytes(s: &Scene) -> usize {
    let shape = |s: &rune::Shape| {
        std::mem::size_of_val(s.ops.as_slice())
            + s.ops
                .iter()
                .map(|op| match op {
                    rune::shape::Op::FillDiagram { spec, budget, .. } => {
                        spec.heap_bytes()
                            + budget
                                .as_ref()
                                .map_or(0, |_| std::mem::size_of::<rune::shape::PathBudget>())
                    }
                    _ => 0,
                })
                .sum::<usize>()
    };
    std::mem::size_of::<Scene>()
        + s.title.as_ref().map_or(0, String::len)
        + s.pieces
            .iter()
            .map(|p| std::mem::size_of_val(p) + p.key.len() + shape(&p.shape)
                + p.route.as_deref().map_or(0, std::mem::size_of_val))
            .sum::<usize>()
        + s.labels
            .iter()
            .map(|l| std::mem::size_of_val(l) + l.text.len())
            .sum::<usize>()
        + s.label_keys
            .iter()
            .map(|k| std::mem::size_of_val(k) + k.0.len())
            .sum::<usize>()
        + s.hovers
            .iter()
            .map(|h| {
                std::mem::size_of_val(h)
                    + h.key.len()
                    + shape(&h.lit)
                    + std::mem::size_of_val(h.labels.as_slice())
            })
            .sum::<usize>()
        + s.ops
            .iter()
            .map(|op| std::mem::size_of_val(op) + std::mem::size_of_val(points(op)))
            .sum::<usize>()
}

pub(crate) fn scenes_slot() -> Rc<RefCell<Cache>> {
    rune::runtime_slot_with_trim(
        Cache::default,
        Some(Cache::rest_at),
        Some(Cache::trim_unused_at),
    )
}

#[cfg(test)]
thread_local! {
    /// Scenes built, cached or not (for tests that count a stream's cost).
    pub(crate) static BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A scene (or why it could not be built) and, for one built growing, what its layouts leave
/// for the next build to hold to.
pub(crate) type Built = (Result<Rc<Scene>, MermaidError>, Option<Rc<SteadyMemory>>);

pub(super) fn cached(k: &Lookup<'_>) -> Option<Built> {
    scenes_slot().borrow_mut().get(k)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) fn cached_nearest_width(k: &Lookup<'_>) -> Option<Built> {
    scenes_slot().borrow_mut().get_nearest_width(k)
}

/// Returns the epoch to tag a freshly built scene with, or `None` if `font_epoch()` changed
/// mid-build (outside cold global font initialization `0 -> 1`, which runs in `ensure_fonts`
/// before the first text measurement) so a potentially stale or torn build is not cached.
pub(crate) fn settled_epoch(pre: u64, post: u64) -> Option<u64> {
    if post == pre || (pre == 0 && post == 1) {
        Some(post)
    } else {
        None
    }
}

/// Keeps `b` in the active runtime's scene cache when `font_epoch()` stayed settled across `build`
/// (or completed cold global font initialization `0 -> 1`). Never caches transient browser
/// [`MermaidError::ModuleUnavailable`] responses so diagrams upgrade immediately once
/// `mermaid.wasm` finishes loading.
pub(super) fn cache_built(pre: &Lookup<'_>, b: &Built) {
    if matches!(b.0, Err(MermaidError::ModuleUnavailable)) {
        return;
    }
    let now = rune::text::font_epoch();
    let Some(epoch) = settled_epoch(pre.font_epoch, now) else {
        return;
    };
    if epoch == pre.font_epoch && crate::web_state::web_module_generation() == pre.web_gen {
        scenes_slot().borrow_mut().insert(pre, b.clone());
    } else {
        let post = Lookup::with_epoch(pre.src, pre.style, pre.hover, pre.growing, epoch);
        scenes_slot().borrow_mut().insert(&post, b.clone());
    }
}

/// `src`'s scene, from the cache or built and kept; held to `prev` when it is `Some`.
pub(crate) fn built(
    src: &str,
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
    prev: Option<Option<Rc<SteadyMemory>>>,
) -> Built {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    crate::wasm_host::drain_worker_inbox();
    let key = Lookup::new(src, style, hover, prev.is_some());
    if let Some(b) = cached(&key) {
        return b;
    }
    let b = build(src, style, hover, prev);
    cache_built(&key, &b);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if matches!(b.0, Err(MermaidError::ModuleUnavailable))
        && let Some(held) = cached_nearest_width(&key)
    {
        return held;
    }
    b
}

/// Builds (or reuses a cached) scene for SVG export only, skipping `pieces` and `hovers`
/// construction on a cache miss so dashed lines stay unexpanded and never enter the scene cache
/// without their GPU geometry.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn built_for_svg(src: &str, style: &DiagramStyle) -> Built {
    let key = Lookup::new(src, style, None, false);
    if let Some(b) = cached(&key) {
        return b;
    }
    super::builder::with_svg_only(|| build(src, style, None, None))
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn build(
    src: &str,
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
    prev: Option<Option<Rc<SteadyMemory>>>,
) -> Built {
    #[cfg(test)]
    BUILDS.with(|n| n.set(n.get() + 1));
    // Defensive: a bug in layout must cost a diagram, not the app.
    let safe = || match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        try_scene(src, style, hover)
    })) {
        Ok(res) => res,
        Err(_) => Err(MermaidError::InternalError),
    };
    match prev {
        None => (safe().map(Rc::new), None),
        Some(prev) => {
            let held = prev.as_ref().map_or([0.0; 2], |m| m.size);
            let (s, mut memory) = steady::build(prev, safe);
            // Nor does the card shrink, even as the diagram shrinks to fit a wider layout.
            let s = s.map(|mut s| {
                s.size = [s.size[0].max(held[0]), s.size[1].max(held[1])];
                s
            });
            memory.size = s.as_ref().map_or(held, |s| s.size);
            (s.map(Rc::new), Some(Rc::new(memory)))
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) fn build(
    src: &str,
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
    prev: Option<Option<Rc<SteadyMemory>>>,
) -> Built {
    use crate::header::{HeaderKind, classify_header};
    use crate::wasm_host::SceneDispatch;
    use crate::web_state::JobKey;

    let diagram_hint = match classify_header(src) {
        HeaderKind::Empty => return (Err(MermaidError::Empty), prev.flatten()),
        HeaderKind::Unsupported(header) => {
            return (
                Err(MermaidError::UnsupportedDiagram {
                    header: header.to_owned(),
                }),
                prev.flatten(),
            );
        }
        HeaderKind::Supported(name) => name,
    };
    let growing = prev.is_some();
    let font_epoch = rune::text::font_epoch();
    let module_gen = crate::web_state::web_module_generation();
    let lookup = Lookup::with_epoch(src, style, hover, growing, font_epoch);
    let prev_mem = prev.as_ref().and_then(|p| p.as_deref());
    let held = prev_mem.map_or([0.0; 2], |m| m.size);
    match crate::wasm_host::render_scene_or_enqueue(
        JobKey::Scene(lookup.widthless_hash()),
        lookup.hash,
        src,
        style,
        hover,
        growing,
        None,
        false,
        prev_mem,
        font_epoch,
        module_gen,
        diagram_hint,
    ) {
        SceneDispatch::Pending => (Err(MermaidError::ModuleUnavailable), None),
        SceneDispatch::Settled(res, next_mem) => {
            if growing {
                let mut memory = next_mem.unwrap_or_default();
                let res = res.map(|mut s| {
                    s.size = [s.size[0].max(held[0]), s.size[1].max(held[1])];
                    Rc::new(s)
                });
                memory.size = res.as_ref().map_or(held, |s| s.size);
                (res, Some(Rc::new(memory)))
            } else {
                (res.map(Rc::new), None)
            }
        }
    }
}

/// Inserts a settled off-thread Worker scene into the active runtime's scene cache when both
/// `font_epoch` and `module_gen` remain valid.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn store_async_result(
    src: &str,
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
    growing: bool,
    font_epoch: u64,
    module_gen: u64,
    result: Result<Scene, MermaidError>,
) {
    if matches!(result, Err(MermaidError::ModuleUnavailable)) {
        return;
    }
    if crate::web_state::web_module_generation() != module_gen {
        return;
    }
    let Some(epoch) = settled_epoch(font_epoch, rune::text::font_epoch()) else {
        return;
    };
    let key = Lookup::with_epoch(src, style, hover, growing, epoch);
    scenes_slot()
        .borrow_mut()
        .insert(&key, (result.map(Rc::new), None));
}

/// How many uncached lines back a growing build replays synchronously to keep small diagrams and
/// multi-line streaming chunks deterministic without stalling a frame on a large cold burst or tab
/// switch.
const MAX_HELD_LINES: usize = 12;

/// `src` laid out held to the same source a line shorter, up to [`MAX_HELD_LINES`] uncached lines
/// back. On a larger cold burst (no cached prefix within `MAX_HELD_LINES`), unseen intermediate
/// lines are skipped and only the immediately preceding line is cached so subsequent tokens on
/// the current line still build once.
pub(crate) fn growing(
    src: &str,
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
) -> Result<Rc<Scene>, MermaidError> {
    growing_built(src, style, hover).0
}

/// [`growing`], keeping the layouts of the last line built for the next build to hold to.
pub(super) fn growing_built(
    src: &str,
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
) -> Built {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    crate::wasm_host::drain_worker_inbox();
    let mut chain = vec![src.trim_end()];
    let mut prev = None;
    if let Some(b) = cached(&Lookup::new(chain[0], style, hover, true)) {
        return b;
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if !crate::wasm_host::is_ready() || crate::wasm_host::is_worker_mode() {
        let mut cursor = chain[0];
        let mut settled_prefix = None;
        for _ in 0..MAX_HELD_LINES {
            let Some(shorter) = cursor.rfind('\n').map(|i| cursor[..i].trim_end()) else {
                break;
            };
            if let Some(b) = cached(&Lookup::new(shorter, style, hover, true))
                && b.0.is_ok()
            {
                settled_prefix = Some(b);
                break;
            }
            cursor = shorter;
        }
        let next = built(chain[0], style, hover, Some(None));
        if matches!(next.0, Err(MermaidError::ModuleUnavailable))
            && let Some(prev_scene) = settled_prefix
        {
            return prev_scene;
        }
        return next;
    }
    let mut truncated = false;
    while let Some(shorter) = chain
        .last()
        .and_then(|s| s.rfind('\n').map(|i| s[..i].trim_end()))
    {
        if let Some(b) = cached(&Lookup::new(shorter, style, hover, true)) {
            prev = b.1;
            break;
        }
        if chain.len() >= MAX_HELD_LINES {
            truncated = true;
            break;
        }
        chain.push(shorter);
    }
    let last = chain[0];
    // On a large cold burst with no cached prefix within `MAX_HELD_LINES`, nobody ever saw the
    // earlier intermediate lines: keep only `before` (the line right before `last`, cached for
    // subsequent tokens on `last`'s line) so a burst never replays dozens of throwaway layouts.
    let prefixes = if truncated && chain.len() > 2 {
        &chain[1..2]
    } else {
        &chain[1..]
    };
    let before = prefixes.first().copied();
    for &s in prefixes.iter().rev() {
        let pre = (Some(s) == before).then(|| Lookup::new(s, style, hover, true));
        let b = build(s, style, hover, Some(prev));
        if let Some(pre) = pre {
            cache_built(&pre, &b);
        }
        prev = b.1;
    }
    built(last, style, hover, Some(prev))
}

#[cfg(test)]
thread_local! {
    /// A failure the next fence build should return instead of drawing, for tests that exercise
    /// the held-drawing path (a real mid-stream failure needs a size bound, not a bad line: the
    /// parsers skip what they don't read).
    static INJECTED_FAILURE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Makes the next fence build fail with a recoverable error ([`MermaidError::NoItems`]).
#[cfg(test)]
pub(crate) fn inject_failure() {
    INJECTED_FAILURE.with(|n| n.set(n.get() + 1));
}

/// Takes the failure [`inject_failure`] asked for, if any.
#[cfg(test)]
pub(super) fn take_injected_failure() -> Option<MermaidError> {
    INJECTED_FAILURE.with(|n| {
        (n.get() > 0).then(|| {
            n.set(n.get() - 1);
            MermaidError::NoItems {
                diagram: "flowchart".into(),
                line: None,
                statement: None,
            }
        })
    })
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[path = "scenes_tests.rs"]
mod tests;
