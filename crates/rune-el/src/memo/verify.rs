//! Opt-in debug stale-reuse verification for [`memo`](super::memo).
//!
//! When enabled (via `RUNE_VERIFY_MEMO=1` / `RUNE_VERIFY_MEMO=panic`, its `RUNE_MEMO_AUDIT`
//! alias, [`Runtime::verify_memos`](crate::Runtime::verify_memos), or [`set_verify_mode`]), a
//! memo cache hit re-runs the memo's closure inside an isolated [`Verification`] probe and
//! structurally compares the freshly built [`El`] tree against the reused cached tree (ignoring
//! non-semantic closure pointer identity). Any mismatch is reported with the memo id, element
//! path, and differing property, and panics in strict mode.
//!
//! Compiles to zero overhead in release builds (`cfg(not(debug_assertions))`) and performs zero
//! extra closure evaluations when disabled in debug builds.

#[cfg(debug_assertions)]
mod diff;

#[cfg(debug_assertions)]
use std::cell::{Cell, RefCell};
#[cfg(debug_assertions)]
use std::rc::Rc;
#[cfg(debug_assertions)]
use std::sync::OnceLock;

#[cfg(debug_assertions)]
use crate::El;

#[cfg(debug_assertions)]
use super::cached::{
    SCOPE_TAG_DIGEST, SCOPE_TAG_NAMED, ScopeFrame, current_owner_path, current_scope_hash,
    current_virtual_row, write_scope_prefix,
};
#[cfg(debug_assertions)]
use super::key::DigestKey;
#[cfg(debug_assertions)]
use super::region::Verification;
#[cfg(debug_assertions)]
use super::{Built, BuiltRc, SCOPES, hash_of, provided};

/// How debug builds verify [`memo`](super::memo) cache hits for stale reuse.
///
/// Off by default unless `RUNE_VERIFY_MEMO` (or `RUNE_MEMO_AUDIT`) is set (`1`/`warn` for
/// warnings, `panic`/`strict` to panic on mismatch, or an integer `N` / `warn:N` / `panic:N` /
/// `strict:N` to sample every `N`th hit). Always a no-op in release builds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MemoVerifyMode {
    /// Do not re-run memo closures on cache hits (default, zero extra work).
    #[default]
    Off,
    /// Re-run and compare every `every`-th hit (`1` = every hit), log a warning to stderr, and
    /// record the diagnostic.
    Warn {
        /// Sample cadence in hits (`0` is treated as `1`).
        every: u32,
    },
    /// Like [`Self::Warn`], and panic immediately on the first stale reuse detected.
    Strict {
        /// Sample cadence in hits (`0` is treated as `1`).
        every: u32,
    },
}

impl MemoVerifyMode {
    /// Disabled (default).
    pub const OFF: Self = Self::Off;
    /// Verify every memo hit and report stale reuse as a warning.
    pub const WARN: Self = Self::Warn { every: 1 };
    /// Verify every memo hit and panic on the first stale reuse.
    pub const STRICT: Self = Self::Strict { every: 1 };

    /// Verify every `n`-th memo hit and report stale reuse as a warning (`0` clamps to `1`).
    #[inline]
    pub const fn warn_every(n: u32) -> Self {
        Self::Warn { every: if n == 0 { 1 } else { n } }
    }

    /// Verify every `n`-th memo hit and panic on the first stale reuse (`0` clamps to `1`).
    #[inline]
    pub const fn strict_every(n: u32) -> Self {
        Self::Strict { every: if n == 0 { 1 } else { n } }
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub const fn sample_every(self) -> Option<(u32, bool)> {
        match self {
            Self::Off => None,
            Self::Warn { every } => Some((if every == 0 { 1 } else { every }, false)),
            Self::Strict { every } => Some((if every == 0 { 1 } else { every }, true)),
        }
    }
}

#[cfg(debug_assertions)]
struct VerifyProbe {
    path: Vec<ScopeFrame>,
    pure_counts: rune_core::HashMap<(u64, u64, u64, u64), u32>,
    seen: rune_core::HashSet<Rc<str>>,
    scratch: String,
}

#[cfg(debug_assertions)]
rune_core::tls::thread_local! {
    static VERIFY_OVERRIDE: Cell<Option<MemoVerifyMode>> = const { Cell::new(None) };
    static REGION_VERIFY_OVERRIDE: Cell<Option<MemoVerifyMode>> = const { Cell::new(None) };
    static STALE_WARNINGS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static VERIFY_PROBE: RefCell<Option<VerifyProbe>> = const { RefCell::new(None) };
}

/// Whether a debug verification probe is currently active on this thread.
#[cfg(all(debug_assertions, any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn has_verify_probe() -> bool {
    VERIFY_PROBE.with_borrow(Option::is_some)
}

/// Returns `(scope_hash, virtual_row)` for the active verification probe's mirrored scope path,
/// matching the exact scope identity a live build of the probed memo or region receives.
#[cfg(debug_assertions)]
pub(super) fn probe_scope(retained_region: u64) -> Option<(u64, u64)> {
    VERIFY_PROBE.with_borrow(|slot| {
        let probe = slot.as_ref()?;
        Some((current_scope_hash(&probe.path, retained_region), current_virtual_row()))
    })
}

#[cfg(debug_assertions)]
#[must_use]
pub(super) struct ProbeGuard {
    prev: Option<VerifyProbe>,
}

#[cfg(debug_assertions)]
impl Drop for ProbeGuard {
    fn drop(&mut self) {
        VERIFY_PROBE.with_borrow_mut(|slot| *slot = self.prev.take());
    }
}

#[cfg(debug_assertions)]
#[must_use]
pub(super) struct FrameGuard;

#[cfg(debug_assertions)]
impl Drop for FrameGuard {
    fn drop(&mut self) {
        VERIFY_PROBE.with_borrow_mut(|slot| {
            if let Some(probe) = slot.as_mut() {
                probe.path.pop();
            }
        });
    }
}

#[cfg(debug_assertions)]
pub(super) enum NamedStep {
    Plain,
    Reuse(BuiltRc, Option<Rc<str>>),
    Run(FrameGuard),
}

#[cfg(debug_assertions)]
fn named_frame(full_id: Rc<str>, vrow: u64, retained: u64) -> ScopeFrame {
    ScopeFrame::Named {
        scope_hash: hash_of(&(SCOPE_TAG_NAMED, full_id.as_ref())).max(1),
        id: full_id,
        virtual_row: vrow,
        retained_region: retained,
    }
}

/// Starts tracking nested memo/cached paths for an active verification probe without mutating
/// `Scope::path` or `MemoCache`.
#[cfg(debug_assertions)]
pub(super) fn enter_probe(name: &str) -> ProbeGuard {
    let next = SCOPES.with_borrow(|scopes| {
        let s = scopes.last().filter(|s| s.verifying)?;
        let mut path = s.path.clone();
        let mut scratch = String::new();
        let vrow = current_virtual_row();
        let full_id: Rc<str> =
            if write_scope_prefix(&mut scratch, &mut path, s.retained_region, vrow, name.len()) {
                scratch.push_str(name);
                scratch.as_str().into()
            } else {
                Rc::from(name)
            };
        path.push(named_frame(full_id, vrow, s.retained_region));
        Some(VerifyProbe {
            path,
            pure_counts: rune_core::HashMap::default(),
            seen: rune_core::HashSet::default(),
            scratch,
        })
    });
    let prev = VERIFY_PROBE.with_borrow_mut(|slot| std::mem::replace(slot, next));
    ProbeGuard { prev }
}

/// Resolves a named `memo` / `memo_unverified` / `region` invoked during a verification probe.
/// Unverified hits return their cached snapshot read-only without re-running `build`; verified
/// memos and misses push a temporary path frame so deeper `memo_unverified` children resolve.
#[cfg(debug_assertions)]
pub(super) fn named_step(name: &str, raw_version: u64, verify: bool) -> NamedStep {
    SCOPES.with_borrow(|scopes| {
        let Some(s) = scopes.last().filter(|s| s.verifying) else {
            return NamedStep::Plain;
        };
        VERIFY_PROBE.with_borrow_mut(|slot| {
            let Some(probe) = slot.as_mut() else {
                return NamedStep::Plain;
            };
            let vrow = current_virtual_row();
            let prefixed = write_scope_prefix(
                &mut probe.scratch,
                &mut probe.path,
                s.retained_region,
                vrow,
                name.len(),
            );
            let full_id: Rc<str> = if prefixed {
                probe.scratch.push_str(name);
                probe.scratch.as_str().into()
            } else {
                Rc::from(name)
            };
            if probe.seen.insert(full_id.clone())
                && !verify
                && let Some(e) = s.cache.entries.get(full_id.as_ref())
                && e.version == hash_of(&(raw_version, s.env))
                && provided::ids_eq(&e.cold.provided, &s.provided)
                && e.reads.get().is_none_or(|r| r.holds_sync(Some(&s.seen)))
            {
                return NamedStep::Reuse(e.built.clone(), e.key.clone());
            }
            probe.path.push(named_frame(full_id, vrow, s.retained_region));
            NamedStep::Run(FrameGuard)
        })
    })
}

/// Pushes a probe-local `cached()` digest frame without touching `MemoCache::pure_counts`.
#[cfg(debug_assertions)]
pub(super) fn push_digest_frame(h1: u64, h2: u64) -> Option<FrameGuard> {
    SCOPES.with_borrow(|scopes| {
        let s = scopes.last().filter(|s| s.verifying)?;
        VERIFY_PROBE.with_borrow_mut(|slot| {
            let probe = slot.as_mut()?;
            let vrow = current_virtual_row();
            let scope = current_scope_hash(&probe.path, s.retained_region);
            let occ = *probe
                .pure_counts
                .entry((scope, vrow, h1, h2))
                .and_modify(|c| *c += 1)
                .or_insert(0);
            let dk = DigestKey { scope, virtual_row: vrow, h1, h2, occ };
            let owner_path = current_owner_path(&probe.path);
            probe.path.push(ScopeFrame::Digest {
                key: dk,
                scope_hash: hash_of(&(SCOPE_TAG_DIGEST, dk)).max(1),
                retained_region: s.retained_region,
                owner_path,
                prefix: None,
            });
            Some(FrameGuard)
        })
    })
}

/// Overrides this thread's debug [`memo`](super::memo) stale-reuse verification mode.
///
/// Takes precedence over `RUNE_VERIFY_MEMO` / `RUNE_MEMO_AUDIT`. Per-runtime settings configured
/// via [`Runtime::verify_memos`](crate::Runtime::verify_memos) take precedence over this setting.
/// Call [`clear_verify_mode`] to restore environment-variable resolution. No-op in release builds.
pub fn set_verify_mode(mode: MemoVerifyMode) {
    #[cfg(debug_assertions)]
    VERIFY_OVERRIDE.set(Some(mode));
    #[cfg(not(debug_assertions))]
    let _ = mode;
}

/// Clears any thread-local override set by [`set_verify_mode`], falling back to
/// `RUNE_VERIFY_MEMO` / `RUNE_MEMO_AUDIT` (or [`MemoVerifyMode::Off`]). No-op in release builds.
pub fn clear_verify_mode() {
    #[cfg(debug_assertions)]
    VERIFY_OVERRIDE.set(None);
}

/// The active thread-level debug [`memo`](super::memo) verification mode (from [`set_verify_mode`]
/// or `RUNE_VERIFY_MEMO`). Always [`MemoVerifyMode::Off`] in release builds.
pub fn verify_mode() -> MemoVerifyMode {
    #[cfg(debug_assertions)]
    {
        VERIFY_OVERRIDE.get().unwrap_or_else(env_mode)
    }
    #[cfg(not(debug_assertions))]
    {
        MemoVerifyMode::Off
    }
}

/// Stale-[`memo`](super::memo) diagnostics recorded on this thread in debug builds; always empty
/// in release builds.
pub fn stale_memo_reuses() -> Vec<String> {
    #[cfg(debug_assertions)]
    {
        STALE_WARNINGS.with_borrow(Clone::clone)
    }
    #[cfg(not(debug_assertions))]
    {
        Vec::new()
    }
}

/// Clears stale-[`memo`](super::memo) diagnostics recorded on this thread. No-op in release builds.
pub fn clear_stale_memo_reuses() {
    #[cfg(debug_assertions)]
    STALE_WARNINGS.with_borrow_mut(Vec::clear);
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn parse_env_mode(raw: &str) -> MemoVerifyMode {
    let v = raw.trim();
    if v.is_empty()
        || v.eq_ignore_ascii_case("0")
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
    {
        return MemoVerifyMode::Off;
    }
    if v.eq_ignore_ascii_case("1")
        || v.eq_ignore_ascii_case("warn")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
    {
        return MemoVerifyMode::WARN;
    }
    if v.eq_ignore_ascii_case("panic") || v.eq_ignore_ascii_case("strict") {
        return MemoVerifyMode::STRICT;
    }
    if let Some((prefix, rest)) = v.split_once(':') {
        let prefix = prefix.trim();
        let rest = rest.trim();
        if let Ok(n) = rest.parse::<u32>() {
            if prefix.eq_ignore_ascii_case("panic") || prefix.eq_ignore_ascii_case("strict") {
                return if n == 0 { MemoVerifyMode::Off } else { MemoVerifyMode::strict_every(n) };
            }
            if prefix.eq_ignore_ascii_case("warn") {
                return if n == 0 { MemoVerifyMode::Off } else { MemoVerifyMode::warn_every(n) };
            }
        }
    }
    if let Ok(n) = v.parse::<u32>() {
        return if n == 0 { MemoVerifyMode::Off } else { MemoVerifyMode::warn_every(n) };
    }
    MemoVerifyMode::WARN
}

#[cfg(debug_assertions)]
fn env_mode() -> MemoVerifyMode {
    static MODE: OnceLock<MemoVerifyMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = crate::env::var("RUNE_VERIFY_MEMO")
            .or_else(|| crate::env::var("RUNE_MEMO_AUDIT"));
        raw.as_deref().map_or(MemoVerifyMode::Off, parse_env_mode)
    })
}

/// Decides whether the current memo cache hit should run a verification probe, advancing the
/// cache's sample counter when verification is enabled. Returns `Some(strict)` when the hit
/// should be verified, or `None` to skip immediately with zero extra work.
#[cfg(debug_assertions)]
#[inline]
#[doc(hidden)] pub fn should_verify_hit() -> Option<bool> {
    SCOPES.with_borrow_mut(|scopes| {
        let s = scopes.last_mut().filter(|s| !s.verifying)?;
        let mode = s.cache.verify_mode.unwrap_or_else(verify_mode);
        let (every, strict) = mode.sample_every()?;
        let hit = s.cache.verify_hits;
        s.cache.verify_hits = hit.wrapping_add(1);
        (hit % u64::from(every) == 0).then_some(strict)
    })
}

#[cfg(debug_assertions)]
fn region_env_mode() -> MemoVerifyMode {
    static MODE: OnceLock<MemoVerifyMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = crate::env::var("RUNE_VERIFY_REGION")
            .or_else(|| crate::env::var("RUNE_VERIFY_MEMO"))
            .or_else(|| crate::env::var("RUNE_MEMO_AUDIT"));
        raw.as_deref().map_or(MemoVerifyMode::Off, parse_env_mode)
    })
}

/// RAII guard returned by [`guard_region_verify`] that restores the previous thread-local
/// `region` / `RetainedRegion` debug verification override on drop. No-op in release builds.
#[doc(hidden)]
pub struct RegionVerifyGuard {
    #[cfg(debug_assertions)]
    prev: Option<MemoVerifyMode>,
}

#[cfg(debug_assertions)]
impl Drop for RegionVerifyGuard {
    fn drop(&mut self) {
        REGION_VERIFY_OVERRIDE.set(self.prev);
    }
}

/// Overrides debug `region` / `RetainedRegion` verification on the current thread until the
/// returned guard is dropped, leaving `memo` / `cached` verification untouched. Safe for parallel
/// tests (thread-local, no process env mutation) and a no-op in release builds.
#[doc(hidden)]
pub fn guard_region_verify(mode: MemoVerifyMode) -> RegionVerifyGuard {
    #[cfg(debug_assertions)]
    {
        let prev = REGION_VERIFY_OVERRIDE.replace(Some(mode));
        RegionVerifyGuard { prev }
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = mode;
        RegionVerifyGuard {}
    }
}

#[cfg(debug_assertions)]
#[inline]
fn active_region_mode(scope_mode: Option<MemoVerifyMode>) -> MemoVerifyMode {
    scope_mode
        .or_else(|| REGION_VERIFY_OVERRIDE.get())
        .or_else(|| VERIFY_OVERRIDE.get())
        .unwrap_or_else(region_env_mode)
}

/// Whether debug stale-region verification (and [`RetainedRegion`](super::RetainedRegion) debug
/// `print_el` snapshot capture) is enabled for the active memo scope or thread, without advancing
/// the hit-sampling counter.
#[cfg(debug_assertions)]
#[inline]
#[doc(hidden)] pub fn region_verify_enabled() -> bool {
    SCOPES.with_borrow(|scopes| {
        let scope_mode = scopes.last().and_then(|s| s.cache.verify_mode);
        active_region_mode(scope_mode).sample_every().is_some()
    })
}

/// Decides whether the current [`region`](super::region) cache hit should run its debug rebuild
/// and `print_el` check, advancing the cache's sample counter when verification is enabled.
/// Returns `Some(strict)` when the hit should be verified, or `None` to skip immediately with
/// zero extra work (always `None` while already inside a [`Verification`] probe).
#[cfg(debug_assertions)]
#[inline]
#[doc(hidden)] pub fn should_verify_region_hit() -> Option<bool> {
    SCOPES.with_borrow_mut(|scopes| {
        let s = scopes.last_mut().filter(|s| !s.verifying)?;
        let (every, strict) = active_region_mode(s.cache.verify_mode).sample_every()?;
        let hit = s.cache.verify_hits;
        s.cache.verify_hits = hit.wrapping_add(1);
        (hit % u64::from(every) == 0).then_some(strict)
    })
}

/// Evaluates `build` in an isolated verification probe and compares the rebuilt tree against
/// `reused`, reporting any semantic mismatch.
#[cfg(debug_assertions)]
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn verify_memo_hit(
    reused: &El,
    built: &Built,
    key: &str,
    strict: bool,
    site: &std::panic::Location<'_>,
    build: &mut dyn FnMut() -> El,
) {
    let fresh = {
        let _verify = Verification::enter();
        let _probe = enter_probe(key);
        build().key(key)
    };
    let memo_id = built
        .identity
        .as_ref()
        .map_or(key, |(id, _)| id.as_ref());
    if let Some(d) = diff::diff_el(reused, &fresh) {
        record_stale_reuse(memo_id, diff::is_secure_el(reused, &fresh), &d, strict, site);
    }
}

#[cfg(debug_assertions)]
#[cold]
#[inline(never)]
fn record_stale_reuse(
    memo_id: &str,
    secure: bool,
    diff: &diff::MemoDiff,
    strict: bool,
    site: &std::panic::Location<'_>,
) {
    let display_id = if secure { "[redacted]".to_owned() } else { format!("{memo_id:?}") };
    let head = format!("rune: stale memo {display_id} reused at {} ({}", diff.path, diff.kind);
    let detail = match &diff.detail {
        Some(d) => format!("{}: {d}", diff.kind),
        None => diff.kind.to_owned(),
    };
    let message = format!(
        "rune: stale memo {display_id} reused at {} ({detail}) [{}:{}]: version matched while \
         rebuilt subtree differed. Include every input the closure reads in version \
         (set RUNE_VERIFY_MEMO=panic to panic).",
        diff.path,
        site.file(),
        site.line(),
    );
    let mut is_new_for_scope = true;
    SCOPES.with_borrow_mut(|scopes| {
        if let Some(s) = scopes.last_mut() {
            if s.cache.stale_reuses.iter().any(|w| w.starts_with(&head)) {
                is_new_for_scope = false;
            } else {
                s.cache.stale_reuses.push(message.clone());
            }
        }
    });
    STALE_WARNINGS.with_borrow_mut(|w| {
        if !w.iter().any(|existing| existing.starts_with(&head)) {
            w.push(message.clone());
        }
    });
    if is_new_for_scope || strict {
        eprintln!("{message}");
    }
    if strict {
        panic!("{message}");
    }
}