//! `RUNE_COMMIT_BUDGET_MS=N` (or `App::commit_budget`): flags commits that take longer than the
//! configured threshold, with where the time went (view, layout, text, apply) and what made the
//! frame commit. Off unless configured, in any build, so it can watch a release build; while off,
//! each phase checks one cached flag and one relaxed atomic. At most one report a second, counting
//! the commits it left out.
//!
//! When `RUNE_COMMIT_BUDGET_MS` is set, it overrides `App::commit_budget` and writes a line to
//! `stderr` (and also emits [`DiagnosticCode::CommitOverBudget`] when a diagnostic listener is
//! installed). When only `App::commit_budget` is set, `stderr` stays quiet and over-budget commits
//! are delivered via [`DiagnosticCode::CommitOverBudget`].
use std::cell::Cell;
use std::sync::OnceLock;

use rune_core::diagnostic::{
    DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, emit, has_listeners,
};

use crate::frame::profile::{PHASES, Phase};
use crate::time::Instant;

/// The budget in ms, when `RUNE_COMMIT_BUDGET_MS` sets one.
fn env_budget() -> Option<f64> {
    static BUDGET: OnceLock<Option<f64>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        rune_core::env::var("RUNE_COMMIT_BUDGET_MS")?
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|ms| ms.is_finite() && *ms > 0.0)
    })
}

/// Resolves `(budget_ms, from_env)` with `RUNE_COMMIT_BUDGET_MS` taking precedence over
/// `App::commit_budget`.
#[inline]
#[doc(hidden)]
pub fn effective_budget(env_ms: Option<f64>, app_ms: Option<f64>) -> Option<(f64, bool)> {
    if let Some(ms) = env_ms.filter(|ms| ms.is_finite() && *ms > 0.0) {
        return Some((ms, true));
    }
    app_ms
        .filter(|ms| ms.is_finite() && *ms > 0.0)
        .map(|ms| (ms, false))
}

#[inline]
fn active_budget() -> Option<(f64, bool)> {
    effective_budget(env_budget(), rune_runtime::runtime::watchdog::commit_budget_ms())
}

#[inline(always)]
#[doc(hidden)] pub fn on() -> bool {
    #[cfg(target_arch = "wasm32")]
    return false;
    #[cfg(not(target_arch = "wasm32"))]
    {
        env_budget().is_some() || rune_runtime::runtime::watchdog::commit_budget_ms().is_some()
    }
}

rune_core::tls::thread_local! {
    static TIMES: Cell<[f64; PHASES]> = const { Cell::new([0.0; PHASES]) };
    /// Commits underway on this thread: one inside another counts toward the outer one.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    /// When the last line printed/emitted, and the commits over budget since that it left out.
    static PRINTED: Cell<Option<(Instant, u32)>> = const { Cell::new(None) };
}

/// Phase `phase` took `ms`.
#[doc(hidden)] pub fn add(phase: Phase, ms: f64) {
    TIMES.with(|t| {
        let mut row = t.get();
        row[phase as usize] += ms;
        t.set(row);
    });
}

/// Clears thread-local timing, nesting depth, and rate-limit state for isolated unit tests.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks")))]
#[doc(hidden)]
pub fn reset_for_test() {
    TIMES.set([0.0; PHASES]);
    DEPTH.set(0);
    PRINTED.set(None);
}

/// Times one commit, from [`Commit::start`] to [`Commit::end`].
#[doc(hidden)] pub struct Commit(Option<(Instant, bool)>);

impl Commit {
    #[inline(always)]
    #[doc(hidden)] pub fn start() -> Commit {
        if !on() { return Commit(None); }
        let outer = DEPTH.replace(DEPTH.get() + 1) == 0;
        if outer { TIMES.set([0.0; PHASES]); }
        Commit(Some((crate::time::now(), outer)))
    }

    /// The commit is done; `why` is what made the frame commit, as `CommitWhy` bits.
    #[inline]
    #[doc(hidden)] pub fn end(self, why: u16) {
        self.end_for(why, None);
    }

    /// Like [`Self::end`], tagging emitted diagnostics with `window`.
    #[inline]
    #[doc(hidden)] pub fn end_for(self, why: u16, window: Option<&str>) {
        let Some((start, outer)) = self.0 else { return };
        DEPTH.set(DEPTH.get().saturating_sub(1));
        if !outer { return; }
        let Some((budget, from_env)) = active_budget() else { return };
        let total = start.elapsed().as_secs_f64() * 1000.0;
        if total <= budget { return; }
        let emit_diag = has_listeners();
        if !from_env && !emit_diag { return; }
        let now = crate::time::now();
        let left_out = match PRINTED.get() {
            Some((at, n)) if now.duration_since(at).as_secs_f64() < 1.0 => {
                PRINTED.set(Some((at, n + 1)));
                return;
            }
            Some((_, n)) => n,
            None => 0,
        };
        PRINTED.set(Some((now, 0)));
        let line = format_report(total, budget, from_env, TIMES.get(), why, left_out);
        if from_env {
            eprintln!("{line}");
        }
        if emit_diag {
            emit(
                DiagnosticSubsystem::Runtime,
                DiagnosticSeverity::Degraded,
                DiagnosticCode::CommitOverBudget,
                window,
                line,
            );
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub fn start_raw() -> Option<(Instant, bool)> {
    Commit::start().0
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub fn end_raw(state: (Instant, bool), why: u16, window: Option<&str>) {
    Commit(Some(state)).end_for(why, window);
}

/// The line for a commit that took `total` ms against `RUNE_COMMIT_BUDGET_MS=budget`, its phases
/// timed in `times`.
#[doc(hidden)] pub fn report(total: f64, budget: f64, times: [f64; PHASES], why: u16, left_out: u32) -> String {
    format_report(total, budget, true, times, why, left_out)
}

fn format_report(total: f64, budget: f64, from_env: bool, times: [f64; PHASES], why: u16, left_out: u32) -> String {
    let [view, _, layout, text, _, apply] = times;
    let parts = [("the view", view), ("layout", (layout - text).max(0.0)), ("text", text), ("apply", apply)];
    let top = parts.iter().copied().max_by(|a, b| a.1.total_cmp(&b.1)).filter(|p| p.1 > 0.0);
    let why = crate::runtime::CommitWhy::names(why);
    let mut line = if from_env {
        format!(
            "rune: commit took {total:.1} ms, over RUNE_COMMIT_BUDGET_MS={budget}: view {view:.1}, layout {layout:.1} (text {text:.1}), apply {apply:.1} ms"
        )
    } else {
        format!(
            "rune: commit took {total:.1} ms, over commit_budget={budget:.1} ms: view {view:.1}, layout {layout:.1} (text {text:.1}), apply {apply:.1} ms"
        )
    };
    if let Some((name, ms)) = top {
        std::fmt::Write::write_fmt(&mut line, format_args!("; most in {name} ({:.0}%)", 100.0 * ms / total)).ok();
    }
    if !why.is_empty() {
        line.push_str("; committed for ");
        for (i, name) in why.iter().enumerate() {
            if i > 0 { line.push_str(", "); }
            line.push_str(name);
        }
    }
    if left_out > 0 {
        std::fmt::Write::write_fmt(&mut line, format_args!(" ({left_out} more over budget since the last line)")).ok();
    }
    line
}
