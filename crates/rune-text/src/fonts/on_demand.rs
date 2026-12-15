#![forbid(unsafe_code)]

//! On-demand web font family and Unicode-range registration and fetch state machine.
//!
//! Apps can register font faces that are neither fetched before frame 1 (`App::font_url`) nor
//! fetched eagerly after frame 1 (`App::font_url_later`): instead, each face stays idle until a
//! shaped text run actually references its family (with matching optional weight, italic, and
//! Unicode-range predicates) or falls back past currently loaded SFNT faces on an uncovered code
//! point inside its `unicode_ranges` (as CSS `unicode-range` does).
//!
//! Fetches are deduplicated per URL (`Idle -> Loading -> Loaded | Failed`): concurrent or
//! repeated shaping runs while a fetch is in flight never start a second download, loaded faces
//! never re-fetch, and failed or corrupt downloads latch as `Failed` without retry-looping.

use std::ops::{Range, RangeInclusive};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

mod matching;

use parley::{FontFamilyName, Layout};
use rune_core::tok::TextStyle;

use crate::{Ink, Span, TextSystem};

use matching::collect_matching_urls;

/// Callback invoked by the on-demand registry to start fetching a font URL.
pub type FetchHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Descriptor for an on-demand font fetched only when a shaped run matches it.
///
/// Either `family` or `unicode_ranges` (or both) must be specified:
/// - `family: Some(name)` with empty `unicode_ranges`: fetches when any shaped run references
///   `name` (ASCII case-insensitively) with matching optional `weight` and `italic`.
/// - `family: Some(name)` with non-empty `unicode_ranges`: fetches when a shaped run references
///   `name`, matches optional `weight` and `italic`, and contains a code point in `unicode_ranges`
///   not covered by any already-loaded face of `name`. Registered additively so multiple subsets
///   of one family coexist without replacing earlier subsets.
/// - `family: None` with non-empty `unicode_ranges`: acts as a fallback face (as CSS
///   `unicode-range` does), fetching when a shaped run contains an uncovered code point in
///   `unicode_ranges` with matching optional `weight` and `italic`. Once loaded, its registered
///   family is appended to fallback stacks ahead of the browser platform face.
#[derive(Clone, Debug, PartialEq)]
pub struct LazyFont {
    /// Optional target family name (matched ASCII case-insensitively against requested stacks).
    pub family: Option<String>,
    /// URL (or native local path / `file:` URL) of the TrueType, OpenType, or WOFF2 font file.
    pub url: String,
    /// Optional inclusive CSS font weight range (`1.0..=1000.0`). `None` matches any weight.
    pub weight: Option<RangeInclusive<f32>>,
    /// Optional italic predicate (`Some(true)` = italic only, `Some(false)` = upright only,
    /// `None` = either).
    pub italic: Option<bool>,
    /// Optional inclusive Unicode scalar value ranges (`0..=0x10FFFF`).
    pub unicode_ranges: Vec<RangeInclusive<u32>>,
}

impl LazyFont {
    /// Registers a font at `url` to fetch on demand when a shaped run references `family`.
    pub fn for_family(family: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            family: Some(family.into()),
            url: url.into(),
            weight: None,
            italic: None,
            unicode_ranges: Vec::new(),
        }
    }

    /// Registers a fallback font at `url` to fetch on demand when a shaped run contains an
    /// uncovered code point in `ranges` (matching CSS `unicode-range`).
    pub fn for_ranges(
        url: impl Into<String>,
        ranges: impl IntoIterator<Item = RangeInclusive<u32>>,
    ) -> Self {
        Self {
            family: None,
            url: url.into(),
            weight: None,
            italic: None,
            unicode_ranges: ranges.into_iter().collect(),
        }
    }

    /// Restricts this descriptor to runs referencing `family` (ASCII case-insensitively).
    pub fn with_family(mut self, family: impl Into<String>) -> Self {
        self.family = Some(family.into());
        self
    }

    /// Restricts this descriptor to runs with exact CSS font `weight` (e.g. `700.0`).
    pub fn with_weight(mut self, weight: f32) -> Self {
        self.weight = Some(weight..=weight);
        self
    }

    /// Restricts this descriptor to runs whose CSS weight falls inside `range` (inclusive).
    pub fn with_weight_range(mut self, range: RangeInclusive<f32>) -> Self {
        self.weight = Some(range);
        self
    }

    /// Restricts this descriptor to italic (`true`) or upright (`false`) runs.
    pub fn with_italic(mut self, italic: bool) -> Self {
        self.italic = Some(italic);
        self
    }

    /// Restricts this descriptor to runs containing at least one code point in `ranges`.
    pub fn with_unicode_ranges(
        mut self,
        ranges: impl IntoIterator<Item = RangeInclusive<u32>>,
    ) -> Self {
        self.unicode_ranges = ranges.into_iter().collect();
        self
    }

    /// Whether `weight` satisfies this descriptor's optional weight range.
    pub fn matches_weight(&self, weight: f32) -> bool {
        match &self.weight {
            None => true,
            Some(range) => {
                weight.is_finite() && *range.start() <= weight && weight <= *range.end()
            }
        }
    }

    /// Whether `italic` satisfies this descriptor's optional italic predicate.
    pub fn matches_italic(&self, italic: bool) -> bool {
        self.italic.is_none_or(|want| want == italic)
    }

    /// Whether `ch` satisfies this descriptor's `unicode_ranges` (always `true` when empty).
    pub fn matches_char(&self, ch: char) -> bool {
        if self.unicode_ranges.is_empty() {
            return true;
        }
        let cp = ch as u32;
        self.unicode_ranges
            .iter()
            .any(|range| *range.start() <= cp && cp <= *range.end())
    }
}

/// Per-URL fetch lifecycle state for on-demand web fonts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FetchStatus {
    /// Registered, not yet requested by any shaped run.
    Idle,
    /// Fetch dispatched and currently in flight; duplicate requests are ignored.
    Loading,
    /// Loaded and installed into the font collection.
    Loaded,
    /// Fetch or decode failed; never retried automatically.
    Failed,
}

#[derive(Clone, Debug)]
struct UrlSlot {
    url: String,
    status: FetchStatus,
    families: Vec<String>,
    has_fallback_rule: bool,
    has_unicode_ranges: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Rule {
    family: Option<String>,
    url_idx: usize,
    weight: Option<RangeInclusive<f32>>,
    italic: Option<bool>,
    unicode_ranges: Vec<RangeInclusive<u32>>,
}

impl Rule {
    fn matches_weight(&self, weight: f32) -> bool {
        match &self.weight {
            None => true,
            Some(range) => {
                weight.is_finite() && *range.start() <= weight && weight <= *range.end()
            }
        }
    }

    fn matches_italic(&self, italic: bool) -> bool {
        self.italic.is_none_or(|want| want == italic)
    }

    fn matches_char(&self, ch: char) -> bool {
        if self.unicode_ranges.is_empty() {
            return true;
        }
        let cp = ch as u32;
        self.unicode_ranges
            .iter()
            .any(|range| *range.start() <= cp && cp <= *range.end())
    }
}

fn normalize_lazy_font(font: LazyFont) -> Option<(Option<String>, String, Option<RangeInclusive<f32>>, Option<bool>, Vec<RangeInclusive<u32>>)> {
    let url = font.url.trim();
    if url.is_empty() {
        return None;
    }
    let family = font
        .family
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let weight = match font.weight {
        None => None,
        Some(r) => {
            let (a, b) = (*r.start(), *r.end());
            if !a.is_finite() || !b.is_finite() {
                return None;
            }
            if a <= b { Some(a..=b) } else { Some(b..=a) }
        }
    };
    let mut ranges: Vec<RangeInclusive<u32>> = Vec::with_capacity(font.unicode_ranges.len());
    for r in font.unicode_ranges {
        let start = *r.start();
        let end = (*r.end()).min(0x10_FFFF);
        if start <= end {
            ranges.push(start..=end);
        }
    }
    if family.is_none() && ranges.is_empty() {
        return None;
    }
    Some((family, url.to_owned(), weight, font.italic, ranges))
}

/// Pure, lock-free-mirrorable state machine tracking registered on-demand font rules, per-URL
/// fetch lifecycles, and loaded Unicode-range fallback families.
#[derive(Default)]
pub(crate) struct OnDemandState {
    urls: Vec<UrlSlot>,
    rules: Vec<Rule>,
    fallback_families: Vec<String>,
    queued_fetches: Vec<String>,
}

impl OnDemandState {
    /// Registers `font` without starting a fetch. Returns `true` when a new rule was added.
    pub(crate) fn register(&mut self, font: LazyFont) -> bool {
        let Some((family, url, weight, italic, unicode_ranges)) = normalize_lazy_font(font) else {
            return false;
        };
        let is_fallback = family.is_none();
        let has_ranges = !unicode_ranges.is_empty();
        let url_idx = match self.urls.iter().position(|slot| slot.url == url) {
            Some(idx) => {
                let slot = &mut self.urls[idx];
                slot.has_fallback_rule |= is_fallback;
                slot.has_unicode_ranges |= has_ranges;
                if is_fallback && slot.status == FetchStatus::Loaded {
                    let loaded = slot.families.clone();
                    self.merge_fallback_families(&loaded);
                }
                idx
            }
            None => {
                let idx = self.urls.len();
                self.urls.push(UrlSlot {
                    url,
                    status: FetchStatus::Idle,
                    families: Vec::new(),
                    has_fallback_rule: is_fallback,
                    has_unicode_ranges: has_ranges,
                });
                idx
            }
        };
        let candidate = Rule {
            family,
            url_idx,
            weight,
            italic,
            unicode_ranges,
        };
        if self.rules.iter().any(|existing| {
            existing.url_idx == candidate.url_idx
                && existing.weight == candidate.weight
                && existing.italic == candidate.italic
                && existing.unicode_ranges == candidate.unicode_ranges
                && match (&existing.family, &candidate.family) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    (None, None) => true,
                    _ => false,
                }
        }) {
            return false;
        }
        self.rules.push(candidate);
        true
    }

    pub(crate) fn has_idle(&self) -> bool {
        self.urls.iter().any(|slot| slot.status == FetchStatus::Idle)
    }

    pub(crate) fn has_idle_family_rules(&self) -> bool {
        self.rules.iter().any(|r| {
            r.family.is_some() && self.urls[r.url_idx].status == FetchStatus::Idle
        })
    }

    pub(crate) fn has_idle_fallback_rules(&self) -> bool {
        self.rules.iter().any(|r| {
            r.family.is_none() && self.urls[r.url_idx].status == FetchStatus::Idle
        })
    }

    pub(crate) fn has_fallback_families(&self) -> bool {
        !self.fallback_families.is_empty()
    }

    pub(crate) fn fallback_families(&self) -> &[String] {
        &self.fallback_families
    }

    #[cfg(test)]
    pub(crate) fn status_of(&self, url: &str) -> Option<FetchStatus> {
        self.urls.iter().find(|slot| slot.url == url).map(|slot| slot.status)
    }

    pub(crate) fn url_uses_additive(&self, url: &str) -> bool {
        self.urls
            .iter()
            .find(|slot| slot.url == url)
            .is_some_and(|slot| slot.has_unicode_ranges)
    }

    /// Transitions `url_idx` from `Idle` to `Loading` and returns its URL once; returns `None`
    /// when already `Loading`, `Loaded`, or `Failed`.
    pub(crate) fn mark_loading(&mut self, url_idx: usize) -> Option<String> {
        let slot = self.urls.get_mut(url_idx)?;
        if slot.status != FetchStatus::Idle {
            return None;
        }
        slot.status = FetchStatus::Loading;
        Some(slot.url.clone())
    }

    /// Transitions `url` to `Loaded`, recording its registered families and exposing them as
    /// fallback families when any rule for `url` is a Unicode-range fallback. Returns `true`
    /// when `fallback_families` grew.
    pub(crate) fn mark_loaded(&mut self, url: &str, families: Vec<String>) -> bool {
        let Some(slot) = self.urls.iter_mut().find(|slot| slot.url == url) else {
            return false;
        };
        slot.status = FetchStatus::Loaded;
        slot.families = families.clone();
        let is_fallback = slot.has_fallback_rule;
        if is_fallback {
            self.merge_fallback_families(&families)
        } else {
            false
        }
    }

    /// Transitions `url` to `Failed` so subsequent shaping passes never retry-loop.
    pub(crate) fn mark_failed(&mut self, url: &str) {
        if let Some(slot) = self.urls.iter_mut().find(|slot| slot.url == url) {
            slot.status = FetchStatus::Failed;
        }
    }

    pub(crate) fn queue_fetch(&mut self, url: String) {
        if !self.queued_fetches.contains(&url) {
            self.queued_fetches.push(url);
        }
    }

    pub(crate) fn drain_queued_fetches(&mut self) -> Vec<String> {
        std::mem::take(&mut self.queued_fetches)
    }

    fn merge_fallback_families(&mut self, families: &[String]) -> bool {
        let before = self.fallback_families.len();
        for name in families {
            if !self
                .fallback_families
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(name))
            {
                self.fallback_families.push(name.clone());
            }
        }
        self.fallback_families.len() > before
    }
}

struct GlobalRegistry {
    state: OnDemandState,
    fetcher: Option<FetchHook>,
}

static GLOBAL: Mutex<GlobalRegistry> = Mutex::new(GlobalRegistry {
    state: OnDemandState {
        urls: Vec::new(),
        rules: Vec::new(),
        fallback_families: Vec::new(),
        queued_fetches: Vec::new(),
    },
    fetcher: None,
});

/// Lock-free mirror of `GLOBAL.state.has_idle()`.
static HAS_IDLE: AtomicBool = AtomicBool::new(false);
/// Lock-free mirror of `GLOBAL.state.has_fallback_families()`.
static HAS_FALLBACK_FAMILIES: AtomicBool = AtomicBool::new(false);
/// Monotonic counter incremented whenever a new on-demand rule is registered.
static REG_EPOCH: AtomicU64 = AtomicU64::new(0);
/// Monotonic counter incremented whenever `fallback_families` grows.
static FALLBACK_EPOCH: AtomicU64 = AtomicU64::new(0);

fn apply_global_mirrors(state: &OnDemandState, bump_reg: bool, bump_fallback: bool) {
    HAS_FALLBACK_FAMILIES.store(state.has_fallback_families(), Ordering::Release);
    HAS_IDLE.store(state.has_idle(), Ordering::Release);
    if bump_reg {
        REG_EPOCH.fetch_add(1, Ordering::Release);
    }
    if bump_fallback {
        FALLBACK_EPOCH.fetch_add(1, Ordering::Release);
    }
    if bump_reg || bump_fallback {
        super::families::bump_global_font_epoch();
    }
}

/// Registers `(family, url)` for on-demand fetching without downloading at startup or after
/// frame 1. Fetches once when a shaped text run references `family`.
pub fn register_lazy_font(family: impl Into<String>, url: impl Into<String>) -> bool {
    register_lazy_font_with(LazyFont::for_family(family, url))
}

/// Registers a fallback font at `url` for on-demand fetching when a shaped text run contains an
/// uncovered code point in `ranges` (as CSS `unicode-range` does).
pub fn register_lazy_font_for(
    url: impl Into<String>,
    ranges: impl IntoIterator<Item = RangeInclusive<u32>>,
) -> bool {
    register_lazy_font_with(LazyFont::for_ranges(url, ranges))
}

/// Registers a configured [`LazyFont`] descriptor (family, URL, optional weight/italic/Unicode
/// range predicates) for on-demand fetching.
pub fn register_lazy_font_with(font: LazyFont) -> bool {
    let mut guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    let before_fb = guard.state.fallback_families().len();
    let added = guard.state.register(font);
    let fb_grew = guard.state.fallback_families().len() > before_fb;
    if added || fb_grew {
        apply_global_mirrors(&guard.state, added, fb_grew);
    }
    added
}

/// Installs the host fetcher callback invoked whenever an idle on-demand URL is first requested
/// by shaping. Drains any URLs queued before the fetcher was installed outside the lock.
#[doc(hidden)]
pub fn set_fetcher(hook: FetchHook) {
    let queued = {
        let mut guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        guard.fetcher = Some(Arc::clone(&hook));
        guard.state.drain_queued_fetches()
    };
    for url in queued {
        hook(&url);
    }
}

/// Installs fetched font bytes for `url` into the process-wide font collection (additively when
/// registered with `unicode_ranges`, replacing otherwise), updates the URL's lifecycle state,
/// and returns `true` when new faces or fallback families became available and windows should
/// wake and redraw.
#[doc(hidden)]
pub fn complete_load(url: &str, bytes: Vec<u8>) -> bool {
    let additive = {
        let guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        guard.state.url_uses_additive(url)
    };
    let (families, newly_added) = if additive {
        super::full_faces::add_font_additive_checked(Arc::from(bytes))
    } else {
        super::full_faces::add_font_checked(Arc::from(bytes))
    };
    if families.is_empty() {
        fail_load(url);
        return false;
    }
    let mut guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    let fb_grew = guard.state.mark_loaded(url, families);
    apply_global_mirrors(&guard.state, false, fb_grew);
    newly_added || fb_grew
}

/// Marks `url` as permanently failed so subsequent shaping passes never retry-loop.
#[doc(hidden)]
pub fn fail_load(url: &str) {
    let mut guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    guard.state.mark_failed(url);
    apply_global_mirrors(&guard.state, false, false);
}

#[inline]
pub(crate) fn has_idle() -> bool {
    HAS_IDLE.load(Ordering::Acquire)
}

#[inline]
pub(crate) fn has_fallback_families() -> bool {
    HAS_FALLBACK_FAMILIES.load(Ordering::Acquire)
}

pub(crate) fn fallback_families() -> Vec<String> {
    if !has_fallback_families() {
        return Vec::new();
    }
    GLOBAL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .state
        .fallback_families()
        .to_vec()
}

#[inline]
pub(crate) fn reg_epoch() -> u64 {
    REG_EPOCH.load(Ordering::Acquire)
}

#[inline]
pub(crate) fn fallback_epoch() -> u64 {
    FALLBACK_EPOCH.load(Ordering::Acquire)
}

#[cfg(test)]
pub(crate) struct LocalOnDemand {
    pub(crate) state: OnDemandState,
    pub(crate) fetcher: Option<FetchHook>,
}

impl TextSystem {
    /// Whether global on-demand font registration or loaded fallback families advanced since
    /// this text system last observed them.
    #[inline]
    pub(crate) fn on_demand_behind(&self) -> bool {
        !self.isolated
            && (reg_epoch() != self.on_demand_reg_epoch
                || fallback_epoch() != self.on_demand_fallback_epoch)
    }

    /// Synchronizes late on-demand registrations and loaded fallback families; drops shaped
    /// layouts when either changed so cached layouts re-evaluate against new rules/faces.
    pub(crate) fn follow_on_demand(&mut self) -> bool {
        if self.isolated {
            return false;
        }
        let reg = reg_epoch();
        let fb = fallback_epoch();
        if reg == self.on_demand_reg_epoch && fb == self.on_demand_fallback_epoch {
            return false;
        }
        self.on_demand_reg_epoch = reg;
        self.on_demand_fallback_epoch = fb;
        self.drop_shaped();
        true
    }

    /// Loaded Unicode-range fallback families to insert ahead of `"Rune Platform"` in resolved
    /// family stacks.
    pub(crate) fn on_demand_fallback_families(&self) -> Vec<String> {
        #[cfg(test)]
        if let Some(local) = self.local_on_demand.as_deref() {
            return local.state.fallback_families().to_vec();
        }
        if self.isolated {
            Vec::new()
        } else {
            fallback_families()
        }
    }

    /// Inspects a freshly shaped `layout` against any idle on-demand font rules and dispatches
    /// deduplicated fetches outside the registry lock.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn request_on_demand_fonts(
        &mut self,
        layout: &Layout<Ink>,
        text: &str,
        style: TextStyle,
        spans: &[Span],
        sans: &[FontFamilyName<'_>],
        mono: &[FontFamilyName<'_>],
        span_families: &[(Range<usize>, Vec<FontFamilyName<'static>>)],
        script_families: &[(Range<usize>, Vec<FontFamilyName<'static>>)],
        routes: &[(Range<usize>, super::fallback::Route)],
    ) {
        #[cfg(test)]
        if let Some(mut local) = self.local_on_demand.take() {
            let urls = collect_matching_urls(
                &mut local.state,
                &self.family_aliases,
                &mut self.font_cx,
                layout,
                text,
                style,
                spans,
                sans,
                mono,
                span_families,
                script_families,
                routes,
                self.preferred_emoji.as_deref(),
            );
            let hook = local.fetcher.clone();
            if hook.is_none() {
                for url in &urls {
                    local.state.queue_fetch(url.clone());
                }
            }
            self.local_on_demand = Some(local);
            if let Some(hook) = hook {
                for url in urls {
                    hook(&url);
                }
            }
            return;
        }
        if self.isolated || !has_idle() {
            return;
        }
        let (urls, hook) = {
            let mut guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
            let urls = collect_matching_urls(
                &mut guard.state,
                &self.family_aliases,
                &mut self.font_cx,
                layout,
                text,
                style,
                spans,
                sans,
                mono,
                span_families,
                script_families,
                routes,
                self.preferred_emoji.as_deref(),
            );
            if urls.is_empty() {
                return;
            }
            let hook = guard.fetcher.clone();
            if hook.is_none() {
                for url in &urls {
                    guard.state.queue_fetch(url.clone());
                }
            }
            apply_global_mirrors(&guard.state, false, false);
            (urls, hook)
        };
        if let Some(hook) = hook {
            for url in urls {
                hook(&url);
            }
        }
    }
}

#[cfg(test)]
#[path = "on_demand_tests.rs"]
mod tests;