//! Linux taskbar badge and progress backend using `com.canonical.Unity.LauncherEntry` over the
//! session D-Bus (supported by GNOME Dash-to-Dock / Ubuntu Dock, KDE Plasma Task Manager,
//! Cinnamon, Plank, and compatible docks).
//!
//! Pure URI/path formatting, `a{sv}` property encoding, single-process multi-window aggregation,
//! and the cross-process queued-name aggregation state machine live here so they are covered by
//! deterministic unit tests on every platform and with `--no-default-features`. Live D-Bus I/O
//! lives in `super::dbus` behind `#[cfg(all(target_os = "linux", feature = "dbus"))]` and is a
//! clean no-op when the `dbus` feature is disabled, no desktop ID is configured, or no session
//! bus is available.

#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[allow(unused_imports)] use std::collections::{BTreeSet, HashMap};

#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
use rune_core::fx::FxHashMap;

use crate::taskbar::Taskbar;
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[allow(unused_imports)] use crate::taskbar::TaskbarProgress;

/// D-Bus interface for Unity launcher entry updates.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub const LAUNCHER_INTERFACE: &str = "com.canonical.Unity.LauncherEntry";
/// D-Bus signal member for Unity launcher entry updates.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub const LAUNCHER_SIGNAL: &str = "Update";
/// Well-known bus-name namespace used for opt-in cross-process badge aggregation.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub const AGGREGATOR_NAMESPACE: &str = "dev.rune.TaskbarBadge";
/// D-Bus interface served by the active cross-process badge coordinator.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub const AGGREGATOR_INTERFACE: &str = "dev.rune.TaskbarBadge.Aggregator";

/// D-Bus variant value encoded into a `com.canonical.Unity.LauncherEntry.Update` `a{sv}` dict.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum LauncherValue {
    /// D-Bus `INT64` (`x`).
    I64(i64),
    /// D-Bus `BOOLEAN` (`b`).
    Bool(bool),
    /// D-Bus `DOUBLE` (`d`).
    F64(f64),
}

/// Aggregated launcher state for a single Linux `.desktop` entry.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct LauncherEntryState {
    /// Non-negative summed badge count (`i64` for Unity's `x` wire type).
    #[doc(hidden)] pub count: i64,
    /// Highest-priority progress state across contributing windows or processes.
    #[doc(hidden)] pub progress: TaskbarProgress,
    /// Logical OR of urgency across contributing windows or processes.
    #[doc(hidden)] pub urgent: bool,
}

#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
impl LauncherEntryState {
    /// Cleared launcher entry state (`count = 0`, no progress bar, not urgent).
    #[doc(hidden)] pub const EMPTY: Self = Self {
        count: 0,
        progress: TaskbarProgress::None,
        urgent: false,
    };

    /// Builds a single-window launcher state from Rune's [`Taskbar`].
    ///
    /// Unity `LauncherEntry` only supports integer counts (`count` / `count-visible`) and has no
    /// unnumbered dot badge; [`Taskbar::dot`] therefore contributes `count = 0`
    /// (`count-visible = false`) rather than synthesizing `1`.
    #[doc(hidden)] pub fn from_taskbar(state: &Taskbar) -> Self {
        let progress = state.shown_progress();
        Self {
            count: i64::from(state.count()),
            progress,
            urgent: matches!(progress, TaskbarProgress::Error),
        }
    }

    /// Reconstructs a validated state from cross-process D-Bus `Report` arguments.
    #[doc(hidden)] pub fn from_wire(count: i64, progress_rank: u8, urgent: bool) -> Self {
        let progress = progress_from_rank(progress_rank);
        Self {
            count: count.max(0),
            progress,
            urgent: urgent || matches!(progress, TaskbarProgress::Error),
        }
    }

    /// Encodes `self` into the `(count, progress_rank, urgent)` wire tuple for `Report`.
    #[doc(hidden)] pub fn to_wire(self) -> (i64, u8, bool) {
        (self.count.max(0), progress_rank(self.progress), self.urgent)
    }

    /// Whether no badge, progress bar, or urgency is active.
    #[doc(hidden)] pub fn is_empty(self) -> bool {
        self.count <= 0 && matches!(self.progress, TaskbarProgress::None) && !self.urgent
    }

    /// Combines two launcher contributions: saturating `i64` count sum, highest-priority progress
    /// (`None < Busy/Value < Paused < Error`), and logical OR urgency.
    #[doc(hidden)] pub fn merge(self, other: Self) -> Self {
        let count = self.count.max(0).saturating_add(other.count.max(0));
        let progress = match (self.progress.normalized(), other.progress.normalized()) {
            (TaskbarProgress::Value(a), TaskbarProgress::Value(b)) => {
                TaskbarProgress::Value(a.max(b))
            }
            (TaskbarProgress::Busy, v @ TaskbarProgress::Value(_))
            | (v @ TaskbarProgress::Value(_), TaskbarProgress::Busy) => v,
            (a, b) if progress_rank(b) > progress_rank(a) => b,
            (a, _) => a,
        };
        Self {
            count,
            progress,
            urgent: self.urgent || other.urgent,
        }
    }

    /// Returns the Unity `(progress, progress-visible)` pair for `self.progress`.
    ///
    /// Unity `LauncherEntry` has no separate indeterminate progress flag:
    /// - `None` -> `(0.0, false)`
    /// - `Busy` -> `(0.0, true)`
    /// - `Value(v)` -> `(v.clamp(0.0, 1.0), true)` (`NaN` as `0.0`)
    /// - `Paused` -> `(1.0, true)` (matches Windows' full paused bar)
    /// - `Error` -> `(1.0, true)` with `urgent = true` (matches Windows' full error bar)
    #[doc(hidden)] pub fn progress_fields(self) -> (f64, bool) {
        match self.progress.normalized() {
            TaskbarProgress::None => (0.0, false),
            TaskbarProgress::Busy => (0.0, true),
            TaskbarProgress::Value(v) => (f64::from(v), true),
            TaskbarProgress::Paused | TaskbarProgress::Error => (1.0, true),
        }
    }

    /// Encodes all canonical Unity `LauncherEntry` properties (`a{sv}`) so docks always clear
    /// prior keys on transition back to zero/none/non-urgent.
    #[doc(hidden)] pub fn encode_properties(self) -> [(&'static str, LauncherValue); 5] {
        let count = self.count.max(0);
        let (progress, progress_visible) = self.progress_fields();
        [
            ("count", LauncherValue::I64(count)),
            ("count-visible", LauncherValue::Bool(count > 0)),
            ("progress", LauncherValue::F64(progress)),
            ("progress-visible", LauncherValue::Bool(progress_visible)),
            ("urgent", LauncherValue::Bool(self.urgent)),
        ]
    }
}

/// Priority rank for [`TaskbarProgress`] aggregation (`None < Busy < Paused < Error`).
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub fn progress_rank(progress: TaskbarProgress) -> u8 {
    match progress {
        TaskbarProgress::None => 0,
        TaskbarProgress::Busy | TaskbarProgress::Value(_) => 1,
        TaskbarProgress::Paused => 2,
        TaskbarProgress::Error => 3,
    }
}

/// Decodes a wire progress rank back into [`TaskbarProgress`], clamping out-of-range values to
/// [`TaskbarProgress::Error`].
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub fn progress_from_rank(rank: u8) -> TaskbarProgress {
    match rank {
        0 => TaskbarProgress::None,
        1 => TaskbarProgress::Busy,
        2 => TaskbarProgress::Paused,
        _ => TaskbarProgress::Error,
    }
}

/// Validates an already-trimmed desktop entry ID stem, rejecting empty strings, leading dots,
/// path traversal (`..`), path separators (`/` or `\`), internal whitespace, NUL, or control
/// characters.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub fn validate_desktop_id(id: &str) -> Option<&str> {
    if id.is_empty()
        || id.starts_with('.')
        || id.contains("..")
        || id.contains('/')
        || id.contains('\\')
        || id.chars().any(|c| c == '\0' || c.is_control() || c.is_whitespace())
    {
        return None;
    }
    Some(id)
}

/// Normalizes a bare desktop application identifier (such as `ai.opencode.desktop`,
/// `opencode-rune`, or `com.example.App`) by trimming surrounding whitespace without stripping a
/// trailing `.desktop` segment: Wayland `app_id` / X11 `WM_CLASS` values are never `.desktop`
/// filenames, so reverse-DNS IDs ending in `.desktop` map to `<app-id>.desktop` (for example,
/// `ai.opencode.desktop` -> `ai.opencode.desktop.desktop`).
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub fn normalize_desktop_id(raw: &str) -> Option<String> {
    validate_desktop_id(raw.trim()).map(str::to_owned)
}

/// Normalizes an explicit [`crate::taskbar::set_linux_desktop_id`] override into a bare desktop
/// entry ID. Trims surrounding whitespace and strips at most one trailing `.desktop` filename
/// suffix so callers can pass either a bare ID (`opencode-rune`) or a `.desktop` filename
/// (`opencode-rune.desktop`, `ai.opencode.desktop.desktop`) without doubling `.desktop`.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub fn normalize_desktop_id_override(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let stem = trimmed.strip_suffix(".desktop").unwrap_or(trimmed);
    validate_desktop_id(stem).map(str::to_owned)
}

/// Resolves the effective desktop ID from already-normalized `window_app_id` and
/// `desktop_override` values plus a raw process-wide `process_app_id`, without re-stripping
/// `.desktop` from normalized overrides.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub fn resolve_normalized_desktop_id<'a>(
    window_app_id: Option<&'a str>,
    desktop_override: Option<&'a str>,
    process_app_id: Option<&'a str>,
) -> Option<&'a str> {
    window_app_id
        .or(desktop_override)
        .or_else(|| process_app_id.and_then(|raw| validate_desktop_id(raw.trim())))
}

/// Resolves the effective normalized desktop ID for a window from raw inputs.
///
/// Precedence:
/// 1. Explicit per-window `App::app_id` / `WindowSpec::app_id` override (bare app ID).
/// 2. Explicit process-wide [`crate::taskbar::set_linux_desktop_id`] override (bare ID or
///    `.desktop` filename).
/// 3. Process-wide [`crate::set_app_id`] (bare app ID).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn resolve_desktop_id(
    window_app_id: Option<&str>,
    desktop_override: Option<&str>,
    process_app_id: Option<&str>,
) -> Option<String> {
    window_app_id
        .and_then(normalize_desktop_id)
        .or_else(|| desktop_override.and_then(normalize_desktop_id_override))
        .or_else(|| process_app_id.and_then(normalize_desktop_id))
}

/// Formats a normalized desktop entry ID as a Unity `LauncherEntry` URI
/// (`application://<desktop-id>.desktop`).
///
/// `desktop_id` is a bare desktop entry ID (never a `.desktop` filename), so reverse-DNS IDs
/// ending in `.desktop` resolve to `application://<desktop-id>.desktop` (for example,
/// `application://ai.opencode.desktop.desktop`).
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub fn launcher_app_uri(desktop_id: &str) -> Option<String> {
    validate_desktop_id(desktop_id.trim())
        .map(|stem| ["application://", stem, ".desktop"].concat())
}

/// Deterministic 64-bit FNV-1a digest for mapping arbitrary desktop IDs to safe D-Bus names and
/// object paths without exceeding D-Bus length or character restrictions.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub fn fnv1a_64(input: &str) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Deterministic valid D-Bus object path for emitting `com.canonical.Unity.LauncherEntry.Update`
/// for `desktop_id` (`/com/canonical/unity/launcherentry/e<16-hex>`).
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub fn launcher_object_path(desktop_id: &str) -> Option<String> {
    let stem = validate_desktop_id(desktop_id.trim())?;
    Some(format!("/com/canonical/unity/launcherentry/e{:016x}", fnv1a_64(stem)))
}

/// Deterministic valid D-Bus well-known bus name for cross-process coordination on `desktop_id`
/// (`dev.rune.TaskbarBadge.e<16-hex>`). The `e` prefix guarantees the final element never begins
/// with an ASCII digit regardless of hash value.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub fn coordinator_bus_name(desktop_id: &str) -> Option<String> {
    let stem = validate_desktop_id(desktop_id.trim())?;
    Some(format!("{AGGREGATOR_NAMESPACE}.e{:016x}", fnv1a_64(stem)))
}

/// Deterministic valid D-Bus object path for the cross-process coordinator interface on
/// `desktop_id` (`/dev/rune/TaskbarBadge/e<16-hex>`).
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub fn coordinator_object_path(desktop_id: &str) -> Option<String> {
    let stem = validate_desktop_id(desktop_id.trim())?;
    Some(format!("/dev/rune/TaskbarBadge/e{:016x}", fnv1a_64(stem)))
}

/// A deduplicated single-process aggregate update ready to dispatch for `desktop_id`.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct LauncherUpdate {
    #[doc(hidden)] pub desktop_id: String,
    #[doc(hidden)] pub state: LauncherEntryState,
}

#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct WindowRecord {
    #[doc(hidden)] pub app_id: Option<String>,
    #[doc(hidden)] pub state: LauncherEntryState,
    /// Desktop ID under which this window's state was most recently aggregated.
    #[doc(hidden)] pub resolved_id: Option<String>,
}

/// Per-process multi-window aggregator grouped by resolved `.desktop` ID.
///
/// Lazy: windows that only set `Taskbar::default()` never produce an emission until some window
/// for that desktop ID publishes a non-empty state. Removing the last active window produces a
/// single cleared update (`count = 0, count-visible = false, progress-visible = false,
/// urgent = false`).
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[derive(Default)]
#[doc(hidden)] pub struct WindowAggregator {
    #[doc(hidden)] pub desktop_override: Option<String>,
    #[doc(hidden)] pub windows: FxHashMap<u64, WindowRecord>,
    #[doc(hidden)] pub last_emitted: HashMap<String, LauncherEntryState>,
}

#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
impl WindowAggregator {
    /// Records a per-window `App::app_id` / `WindowSpec::app_id` override.
    #[doc(hidden)] pub fn register_window_app_id(
        &mut self,
        window_id: u64,
        app_id: &str,
        process_app_id: Option<&str>,
    ) -> Vec<LauncherUpdate> {
        let normalized = normalize_desktop_id(app_id);
        let mut dirty = BTreeSet::new();
        let entry = self.windows.entry(window_id).or_default();
        if entry.app_id == normalized {
            return Vec::new();
        }
        if let Some(prev) = entry.resolved_id.take() {
            dirty.insert(prev);
        }
        entry.app_id = normalized;
        let next_id = resolve_normalized_desktop_id(
            entry.app_id.as_deref(),
            self.desktop_override.as_deref(),
            process_app_id,
        )
        .map(str::to_owned);
        if let Some(ref id) = next_id {
            dirty.insert(id.clone());
        }
        entry.resolved_id = next_id;
        self.recompute(dirty, process_app_id)
    }

    /// Updates the explicit process-wide desktop ID override and re-publishes any affected active
    /// launcher entries (clearing the previous URI if windows moved away from it).
    #[doc(hidden)] pub fn set_desktop_id_override(
        &mut self,
        raw: &str,
        process_app_id: Option<&str>,
    ) -> Vec<LauncherUpdate> {
        let next_override = normalize_desktop_id_override(raw);
        if self.desktop_override == next_override {
            return Vec::new();
        }
        self.desktop_override = next_override;
        let mut dirty = BTreeSet::new();
        for record in self.windows.values_mut() {
            let next_id = resolve_normalized_desktop_id(
                record.app_id.as_deref(),
                self.desktop_override.as_deref(),
                process_app_id,
            )
            .map(str::to_owned);
            if record.resolved_id != next_id {
                if let Some(prev) = record.resolved_id.take() {
                    dirty.insert(prev);
                }
                if let Some(ref id) = next_id {
                    dirty.insert(id.clone());
                }
                record.resolved_id = next_id;
            }
        }
        self.recompute(dirty, process_app_id)
    }

    /// Applies `state` for `window_id` and returns any deduplicated launcher updates to publish.
    #[doc(hidden)] pub fn set(
        &mut self,
        window_id: u64,
        state: &Taskbar,
        process_app_id: Option<&str>,
    ) -> Vec<LauncherUpdate> {
        let next_state = LauncherEntryState::from_taskbar(state);
        if next_state.is_empty() && !self.windows.contains_key(&window_id) {
            return Vec::new();
        }
        let mut dirty = BTreeSet::new();
        let record = self.windows.entry(window_id).or_default();
        let next_id = resolve_normalized_desktop_id(
            record.app_id.as_deref(),
            self.desktop_override.as_deref(),
            process_app_id,
        )
        .map(str::to_owned);
        if record.resolved_id != next_id {
            if let Some(prev) = record.resolved_id.take() {
                dirty.insert(prev);
            }
            record.resolved_id = next_id.clone();
        }
        if record.state != next_state {
            record.state = next_state;
            if let Some(id) = next_id {
                dirty.insert(id);
            }
        }
        self.recompute(dirty, process_app_id)
    }

    /// Removes `window_id` on close/destroy and returns any updated or cleared launcher state.
    #[doc(hidden)] pub fn remove(
        &mut self,
        window_id: u64,
        process_app_id: Option<&str>,
    ) -> Vec<LauncherUpdate> {
        let Some(removed) = self.windows.remove(&window_id) else {
            return Vec::new();
        };
        let mut dirty = BTreeSet::new();
        if let Some(id) = removed.resolved_id {
            dirty.insert(id);
        }
        self.recompute(dirty, process_app_id)
    }

    #[doc(hidden)] pub fn recompute(
        &mut self,
        dirty: BTreeSet<String>,
        process_app_id: Option<&str>,
    ) -> Vec<LauncherUpdate> {
        if dirty.is_empty() {
            return Vec::new();
        }
        let mut updates = Vec::with_capacity(dirty.len());
        for desktop_id in dirty {
            let mut combined = LauncherEntryState::EMPTY;
            for record in self.windows.values() {
                let matches = match record.resolved_id.as_deref() {
                    Some(existing) => existing == desktop_id,
                    None => {
                        resolve_normalized_desktop_id(
                            record.app_id.as_deref(),
                            self.desktop_override.as_deref(),
                            process_app_id,
                        ) == Some(desktop_id.as_str())
                    }
                };
                if matches {
                    combined = combined.merge(record.state);
                }
            }
            let emit = match self.last_emitted.get(&desktop_id).copied() {
                None => !combined.is_empty(),
                Some(prev) => prev != combined,
            };
            if emit {
                if combined.is_empty() {
                    self.last_emitted.remove(&desktop_id);
                } else {
                    self.last_emitted.insert(desktop_id.clone(), combined);
                }
                updates.push(LauncherUpdate { desktop_id, state: combined });
            }
        }
        updates
    }
}

#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub use super::peer::{PeerAction, PeerAggregator};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use super::peer::PeerMode;

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub mod runtime {
    use std::sync::Mutex;

    use super::{Taskbar, WindowAggregator};

    #[derive(Default)]
    struct RuntimeState {
        aggregator: WindowAggregator,
        multiprocess: bool,
    }

    static STATE: Mutex<Option<RuntimeState>> = Mutex::new(None);

    fn with_state<R>(f: impl FnOnce(&mut RuntimeState) -> R) -> R {
        let mut guard = crate::sync::lock_unpoisoned(&STATE);
        f(guard.get_or_insert_with(RuntimeState::default))
    }

    #[doc(hidden)] pub fn register_window_app_id(window_id: u64, app_id: &str) {
        let (updates, multiprocess) = with_state(|s| {
            let updates = s.aggregator.register_window_app_id(window_id, app_id, crate::app::app_id());
            (updates, s.multiprocess)
        });
        if !updates.is_empty() {
            crate::taskbar::dbus::dispatch_updates(updates, multiprocess);
        }
    }

    #[doc(hidden)] pub fn set(window_id: u64, state: Taskbar) {
        let (updates, multiprocess) = with_state(|s| {
            let updates = s.aggregator.set(window_id, &state, crate::app::app_id());
            (updates, s.multiprocess)
        });
        if !updates.is_empty() {
            crate::taskbar::dbus::dispatch_updates(updates, multiprocess);
        }
    }

    #[doc(hidden)] pub fn remove(window_id: u64) {
        let (updates, multiprocess) = with_state(|s| {
            let updates = s.aggregator.remove(window_id, crate::app::app_id());
            (updates, s.multiprocess)
        });
        if !updates.is_empty() {
            crate::taskbar::dbus::dispatch_updates(updates, multiprocess);
        }
    }

    #[doc(hidden)] pub fn set_desktop_id(id: &str) {
        let (updates, multiprocess) = with_state(|s| {
            let updates = s.aggregator.set_desktop_id_override(id, crate::app::app_id());
            (updates, s.multiprocess)
        });
        if !updates.is_empty() {
            crate::taskbar::dbus::dispatch_updates(updates, multiprocess);
        }
    }

    #[doc(hidden)] pub fn set_multiprocess_aggregation(enabled: bool) {
        let changed = with_state(|s| {
            if s.multiprocess == enabled {
                false
            } else {
                s.multiprocess = enabled;
                true
            }
        });
        if changed {
            crate::taskbar::dbus::set_multiprocess_if_running(enabled);
        }
    }
}

/// Registers an explicit per-window `App::app_id` / `WindowSpec::app_id` for `window_id`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn register_window_app_id(window_id: u64, app_id: &str) {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    runtime::register_window_app_id(window_id, app_id);
    #[cfg(not(all(target_os = "linux", feature = "dbus")))]
    {
        let _ = (window_id, app_id);
    }
}

/// Applies `state` for Linux native `window_id` without blocking the UI thread.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn set(window_id: u64, state: Taskbar) {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    runtime::set(window_id, state);
    #[cfg(not(all(target_os = "linux", feature = "dbus")))]
    {
        let _ = (window_id, state);
    }
}

/// Removes Linux native `window_id` on close/destroy, updating or clearing the launcher entry.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn remove(window_id: u64) {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    runtime::remove(window_id);
    #[cfg(not(all(target_os = "linux", feature = "dbus")))]
    {
        let _ = window_id;
    }
}

/// Overrides the process-wide Linux `.desktop` entry ID used for Unity `LauncherEntry` updates.
/// Blank strings clear the override back to [`crate::set_app_id`].
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn set_desktop_id(id: &str) {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    runtime::set_desktop_id(id);
    #[cfg(not(all(target_os = "linux", feature = "dbus")))]
    {
        let _ = id;
    }
}

/// Enables or disables optional cross-process D-Bus badge aggregation on Linux.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn set_multiprocess_aggregation(enabled: bool) {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    runtime::set_multiprocess_aggregation(enabled);
    #[cfg(not(all(target_os = "linux", feature = "dbus")))]
    {
        let _ = enabled;
    }
}
