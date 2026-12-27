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

use crate::fonts::css::FontFamilyName;
use rune_core::tok::TextStyle;

use super::FontState;
use super::aliases::FamilyAliases;
use super::collection::FontCollection;
use rune_text_types::Span;

use super::shaped_runs::ShapedLayoutRuns;
use matching::collect_matching_urls;

/// Callback invoked by the on-demand registry to start fetching a font URL.
pub type FetchHook = Arc<dyn Fn(&str) + Send + Sync>;

pub use rune_text_types::font_types::LazyFont;

/// Per-URL fetch lifecycle state for on-demand web fonts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchStatus {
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
    matches_ascii: bool,
}

#[derive(Clone, Copy)]
struct IdleSummary {
    family: bool,
    family_ranged: bool,
    fallback: bool,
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
pub struct OnDemandState {
    urls: Vec<UrlSlot>,
    rules: Vec<Rule>,
    fallback_families: Vec<String>,
    queued_fetches: Vec<String>,
}

impl OnDemandState {
    /// Registers `font` without starting a fetch. Returns `true` when a new rule was added.
    pub fn register(&mut self, font: LazyFont) -> bool {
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
        let matches_ascii = unicode_ranges.is_empty()
            || unicode_ranges.iter().any(|range| {
                let start = *range.start();
                start <= 0x7F && start <= *range.end()
            });
        let candidate = Rule {
            family,
            url_idx,
            weight,
            italic,
            unicode_ranges,
            matches_ascii,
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

    pub fn has_idle(&self) -> bool {
        self.urls.iter().any(|slot| slot.status == FetchStatus::Idle)
    }

    pub fn has_idle_family_rules(&self) -> bool {
        self.rules.iter().any(|r| {
            r.family.is_some() && self.urls[r.url_idx].status == FetchStatus::Idle
        })
    }

    pub fn has_idle_fallback_rules(&self) -> bool {
        self.rules.iter().any(|r| {
            r.family.is_none() && self.urls[r.url_idx].status == FetchStatus::Idle
        })
    }

    fn idle_summary(&self, ascii_only: bool) -> IdleSummary {
        let mut family = false;
        let mut family_ranged = false;
        let mut fallback = false;
        for rule in &self.rules {
            if self.urls[rule.url_idx].status != FetchStatus::Idle {
                continue;
            }
            if ascii_only && !rule.matches_ascii {
                continue;
            }
            if rule.family.is_some() {
                family = true;
                family_ranged |= !rule.unicode_ranges.is_empty();
            } else {
                fallback = true;
            }
            if family_ranged && fallback {
                break;
            }
        }
        IdleSummary {
            family,
            family_ranged,
            fallback,
        }
    }

    pub fn has_fallback_families(&self) -> bool {
        !self.fallback_families.is_empty()
    }

    pub fn fallback_families(&self) -> &[String] {
        &self.fallback_families
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn status_of(&self, url: &str) -> Option<FetchStatus> {
        self.urls.iter().find(|slot| slot.url == url).map(|slot| slot.status)
    }

    pub fn url_uses_additive(&self, url: &str) -> bool {
        self.urls
            .iter()
            .find(|slot| slot.url == url)
            .is_some_and(|slot| slot.has_unicode_ranges)
    }

    /// Returns the merged post-load `unicode-range` restriction for `url`, or an empty `Vec` when
    /// `url` is unknown or any rule targeting `url` is unrestricted.
    pub fn url_unicode_ranges(&self, url: &str) -> Vec<RangeInclusive<u32>> {
        let Some(url_idx) = self.urls.iter().position(|slot| slot.url == url) else {
            return Vec::new();
        };
        let mut combined = Vec::new();
        for rule in &self.rules {
            if rule.url_idx != url_idx {
                continue;
            }
            if rule.unicode_ranges.is_empty() {
                return Vec::new();
            }
            combined.extend(rule.unicode_ranges.iter().cloned());
        }
        rune_text_types::font_types::normalize_unicode_ranges(combined)
    }

    /// Transitions `url_idx` from `Idle` to `Loading` and returns its URL once; returns `None`
    /// when already `Loading`, `Loaded`, or `Failed`.
    pub fn mark_loading(&mut self, url_idx: usize) -> Option<String> {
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
    pub fn mark_loaded(&mut self, url: &str, families: Vec<String>) -> bool {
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
    pub fn mark_failed(&mut self, url: &str) {
        if let Some(slot) = self.urls.iter_mut().find(|slot| slot.url == url) {
            slot.status = FetchStatus::Failed;
        }
    }

    pub fn queue_fetch(&mut self, url: String) {
        if !self.queued_fetches.contains(&url) {
            self.queued_fetches.push(url);
        }
    }

    pub fn drain_queued_fetches(&mut self) -> Vec<String> {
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
/// Lock-free mirror of whether any idle rule in `GLOBAL.state` can match ASCII (`U+0000..=U+007F`).
static HAS_IDLE_ASCII: AtomicBool = AtomicBool::new(false);
/// Lock-free mirror of `GLOBAL.state.has_fallback_families()`.
static HAS_FALLBACK_FAMILIES: AtomicBool = AtomicBool::new(false);
/// Monotonic counter incremented whenever a new on-demand rule is registered.
static REG_EPOCH: AtomicU64 = AtomicU64::new(0);
/// Monotonic counter incremented whenever `fallback_families` grows.
static FALLBACK_EPOCH: AtomicU64 = AtomicU64::new(0);

fn apply_global_mirrors(state: &OnDemandState, bump_reg: bool, bump_fallback: bool) {
    let ascii_idle = state.idle_summary(true);
    HAS_FALLBACK_FAMILIES.store(state.has_fallback_families(), Ordering::Release);
    HAS_IDLE_ASCII.store(ascii_idle.family || ascii_idle.fallback, Ordering::Release);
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
    let (additive, ranges) = {
        let guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        (guard.state.url_uses_additive(url), guard.state.url_unicode_ranges(url))
    };
    let (families, newly_added) = if additive {
        super::full_faces::add_font_additive_with_ranges_checked(Arc::from(bytes), &ranges)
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
pub fn has_idle() -> bool {
    HAS_IDLE.load(Ordering::Acquire)
}

#[inline]
pub fn has_fallback_families() -> bool {
    HAS_FALLBACK_FAMILIES.load(Ordering::Acquire)
}

pub fn fallback_families() -> Vec<String> {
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
pub fn reg_epoch() -> u64 {
    REG_EPOCH.load(Ordering::Acquire)
}

#[inline]
pub fn fallback_epoch() -> u64 {
    FALLBACK_EPOCH.load(Ordering::Acquire)
}

#[cfg(any(test, feature = "test-hooks"))]
pub struct LocalOnDemand {
    pub state: OnDemandState,
    pub fetcher: Option<FetchHook>,
}

impl FontState {
    /// Whether global on-demand font registration or loaded fallback families advanced since
    /// this text system last observed them.
    #[inline]
    pub fn on_demand_behind(&self) -> bool {
        !self.isolated
            && (reg_epoch() != self.on_demand_reg_epoch
                || fallback_epoch() != self.on_demand_fallback_epoch)
    }

    /// Synchronizes late on-demand registrations and loaded fallback families; drops shaped
    /// layouts when either changed so cached layouts re-evaluate against new rules/faces.
    pub fn follow_on_demand(&mut self) -> bool {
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
    pub fn on_demand_fallback_families(&self) -> Vec<String> {
        #[cfg(any(test, feature = "test-hooks"))]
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
    pub fn request_on_demand_fonts<S: AsRef<[FontFamilyName<'static>]>>(
        &mut self,
        layout: &impl ShapedLayoutRuns,
        text: &str,
        style: TextStyle,
        spans: &[Span],
        sans: &[FontFamilyName<'_>],
        mono: &[FontFamilyName<'_>],
        span_families: &[(Range<usize>, S)],
        script_families: &[(Range<usize>, S)],
        routes: &[(Range<usize>, super::fallback::Route)],
    ) {
        self.request_on_demand_fonts_inner(text, &mut |state, aliases, fonts, preferred_emoji| {
            collect_matching_urls(
                state,
                aliases,
                fonts,
                layout,
                text,
                style,
                spans,
                sans,
                mono,
                span_families,
                script_families,
                routes,
                preferred_emoji,
            )
        });
    }

    #[inline(never)]
    fn request_on_demand_fonts_inner(
        &mut self,
        text: &str,
        collect: &mut dyn FnMut(
            &mut OnDemandState,
            &FamilyAliases,
            &FontCollection,
            Option<&str>,
        ) -> Vec<String>,
    ) {
        if text.is_empty() {
            return;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(mut local) = self.local_on_demand.take() {
            let urls = collect(
                &mut local.state,
                &self.family_aliases,
                &self.fonts,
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
        if self.isolated
            || !has_idle()
            || (!HAS_IDLE_ASCII.load(Ordering::Acquire) && text.is_ascii())
        {
            return;
        }
        let (urls, hook) = {
            let mut guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
            let urls = collect(
                &mut guard.state,
                &self.family_aliases,
                &self.fonts,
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
