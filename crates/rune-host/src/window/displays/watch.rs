//! Display change events (`DisplayEvent`) and cross-platform watcher backing `App::on_displays`.

use rune_core::fx::FxHashMap;

use crate::windows::Display;

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod macos;
#[cfg(target_os = "windows")]
#[path = "win32.rs"]
#[doc(hidden)] pub mod win32;

/// A change in the connected displays reported to [`App::on_displays`](crate::App::on_displays).
///
/// Multiple changes observed together are delivered in order: [`Removed`](Self::Removed) first,
/// then [`Changed`](Self::Changed), then [`Added`](Self::Added).
#[derive(Clone, Debug, PartialEq)]
pub enum DisplayEvent {
    /// A display was connected or became active.
    Added(Display),
    /// A previously connected display was disconnected or deactivated.
    Removed(Display),
    /// A connected display's geometry, scale, name, or primary status changed.
    Changed(Display),
}

/// Stable identity key for diffing two snapshots of connected displays.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum DisplayKey<'a> {
    Native(crate::NativeDisplayId),
    Synthetic(u64),
    Fallback(Option<&'a str>, usize),
}

fn build_keys(displays: &[Display]) -> Vec<DisplayKey<'_>> {
    // Lazily allocated: only displays with neither a native nor a synthetic id insert.
    let mut seen_fallback: FxHashMap<Option<&str>, usize> = FxHashMap::default();
    displays
        .iter()
        .map(|d| {
            if let Some(id) = d.native_id() {
                DisplayKey::Native(id)
            } else if let Some(id) = d.id.as_ref().and_then(crate::DisplayId::synthetic_id) {
                DisplayKey::Synthetic(id)
            } else {
                let name = d.name.as_deref();
                let ordinal = *seen_fallback.entry(name).and_modify(|n| *n += 1).or_insert(0);
                DisplayKey::Fallback(name, ordinal)
            }
        })
        .collect()
}

/// Display counts at or below this look keys up by a linear scan: no hashing and no map
/// allocation on every Wayland/X11 `poll` for the usual one to four displays.
const LINEAR_KEYS_MAX: usize = 16;

/// Key → index lookup over one snapshot's keys, last index winning for a repeated key (as
/// collecting into a map would).
enum KeyIndex<'k, 'a> {
    Linear(&'k [DisplayKey<'a>]),
    Hashed(FxHashMap<&'k DisplayKey<'a>, usize>),
}

impl<'k, 'a> KeyIndex<'k, 'a> {
    #[doc(hidden)] pub fn new(keys: &'k [DisplayKey<'a>]) -> Self {
        if keys.len() <= LINEAR_KEYS_MAX {
            return Self::Linear(keys);
        }
        // Keys come from the OS's display list (trusted), so Fx hashing is HashDoS-safe here.
        let mut map = FxHashMap::with_capacity_and_hasher(keys.len(), Default::default());
        for (i, k) in keys.iter().enumerate() {
            map.insert(k, i);
        }
        Self::Hashed(map)
    }

    fn get(&self, key: &DisplayKey<'a>) -> Option<usize> {
        match self {
            Self::Linear(keys) => keys.iter().rposition(|k| k == key),
            Self::Hashed(map) => map.get(key).copied(),
        }
    }
}

fn display_changed(a: &Display, b: &Display) -> bool {
    a.name != b.name
        || a.position != b.position
        || a.size != b.size
        || a.scale != b.scale
        || a.primary != b.primary
}

/// Computes the ordered display change events transitioning from `previous` to `current`:
/// removals first (in `previous` order), then changes (in `current` order), then additions
/// (in `current` order).
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn diff_displays(previous: &[Display], current: &[Display]) -> Vec<DisplayEvent> {
    let prev_keys = build_keys(previous);
    let curr_keys = build_keys(current);

    let prev_index = KeyIndex::new(&prev_keys);
    let curr_index = KeyIndex::new(&curr_keys);

    let mut events = Vec::new();
    // 1. Removals first, so shells can tear down overlays for gone displays first.
    for (i, prev) in previous.iter().enumerate() {
        if curr_index.get(&prev_keys[i]).is_none() {
            events.push(DisplayEvent::Removed(prev.clone()));
        }
    }
    // 2. Changes for displays that stayed connected with updated properties.
    for (i, curr) in current.iter().enumerate() {
        if let Some(pi) = prev_index.get(&curr_keys[i])
            && display_changed(&previous[pi], curr)
        {
            events.push(DisplayEvent::Changed(curr.clone()));
        }
    }
    // 3. Additions last.
    for (i, curr) in current.iter().enumerate() {
        if prev_index.get(&curr_keys[i]).is_none() {
            events.push(DisplayEvent::Added(curr.clone()));
        }
    }
    events
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(clippy::large_enum_variant)]
#[derive(Default)]
#[doc(hidden)] pub enum PlatformWatch {
    #[default]
    None,
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    Wayland(crate::platform::wayland::output::OutputWatch),
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    X11,
    #[cfg(target_os = "windows")]
    Win32(win32::Win32DisplayWatch),
    #[cfg(target_os = "macos")]
    MacOS(macos::MacDisplayWatch),
}

/// Event-loop subsystem owning `App::on_displays` hooks, the last reported display snapshot,
/// and the platform-native watcher.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[doc(hidden)] pub struct DisplayWatch {
    #[doc(hidden)] pub hooks: Vec<crate::app::OnDisplays>,
    #[doc(hidden)] pub last: Vec<Display>,
    #[doc(hidden)] pub started: bool,
    #[doc(hidden)] pub platform: PlatformWatch,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl DisplayWatch {
    /// Whether `add_hooks` must start the platform display watcher given `hooks_empty` and
    /// `is_windows`. On Windows, `WM_DISPLAYCHANGE` also drives lightweight DirectComposition
    /// surface revalidation after RDP/display topology transitions, so the hidden Win32 listener
    /// stays wired even when the app registered no user `App::on_displays` callbacks.
    #[doc(hidden)] pub const fn should_start_platform(hooks_empty: bool, is_windows: bool) -> bool {
        is_windows || !hooks_empty
    }

    /// Registers `hooks` and starts the platform display watch on the first registration
    /// (and unconditionally on Windows so `WM_DISPLAYCHANGE` always revalidates surfaces).
    #[doc(hidden)] pub fn add_hooks(
        &mut self,
        hooks: Vec<crate::app::OnDisplays>,
        event_loop: &winit::event_loop::ActiveEventLoop,
        initial: Option<&[Display]>,
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
        let had_hooks = !self.hooks.is_empty();
        self.hooks.extend(hooks);
        if !Self::should_start_platform(self.hooks.is_empty(), cfg!(target_os = "windows")) {
            return;
        }
        if !self.started {
            self.started = true;
            self.start_platform(event_loop, initial, proxy);
        } else if !had_hooks && !self.hooks.is_empty() {
            let first_read = super::read(event_loop);
            self.seed_from_first_read(initial, first_read);
        }
    }

    fn start_platform(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        initial: Option<&[Display]>,
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            let _ = proxy;
            if crate::window::is_wayland(event_loop) {
                use winit::platform::wayland::ActiveEventLoopExtWayland;
                if let Some(display_ptr) = event_loop.wayland_display_ptr().map(|p| p.as_ptr() as usize)
                    && let Some(watch) = crate::platform::wayland::output::OutputWatch::new(display_ptr)
                {
                    let first_read = super::read_from_wayland_watch(event_loop, &watch);
                    self.platform = PlatformWatch::Wayland(watch);
                    self.seed_from_optional_first_read(initial, first_read, || super::collect(event_loop));
                    return;
                }
                self.last = initial.map_or_else(|| super::collect(event_loop), <[Display]>::to_vec);
            } else {
                self.platform = PlatformWatch::X11;
                let first_read = super::read(event_loop);
                self.seed_from_first_read(initial, first_read);
            }
        }
        #[cfg(target_os = "windows")]
        {
            let wake_proxy = proxy.clone();
            let wake = std::sync::Arc::new(move || {
                wake_proxy.send_event(crate::window::WakeEvent::DisplaysChanged).ok();
            });
            if let Some(watch) = win32::Win32DisplayWatch::new(wake) {
                self.platform = PlatformWatch::Win32(watch);
            }
            if !self.hooks.is_empty() {
                let first_read = super::read(event_loop);
                self.seed_from_first_read(initial, first_read);
            }
        }
        #[cfg(target_os = "macos")]
        {
            let wake_proxy = proxy.clone();
            let wake = std::sync::Arc::new(move || {
                wake_proxy.send_event(crate::window::WakeEvent::DisplaysChanged).ok();
            });
            if let Some(watch) = macos::MacDisplayWatch::new(wake) {
                self.platform = PlatformWatch::MacOS(watch);
            }
            let first_read = super::read(event_loop);
            self.seed_from_first_read(initial, first_read);
        }
        #[cfg(not(any(
            target_os = "windows",
            target_os = "macos",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
        )))]
        {
            let _ = proxy;
            self.last = initial.map_or_else(|| super::collect(event_loop), <[Display]>::to_vec);
        }
    }

    /// Seeds `self.last` from `initial` (when the launch factory already gave the app a display
    /// list) and diffs it against the watch's `first_read` so outputs unplugged, changed, or
    /// plugged in between initial enumeration and watch registration are reported in order
    /// (`Removed`, `Changed`, `Added`). When `initial` is `None`, `first_read` becomes the
    /// starting snapshot directly without invoking hooks.
    #[doc(hidden)] pub fn seed_from_first_read(
        &mut self,
        initial: Option<&[Display]>,
        first_read: Vec<Display>,
    ) {
        match initial {
            Some(initial) => {
                self.last = initial.to_vec();
                self.apply_snapshot(first_read);
            }
            None => {
                super::remember(&first_read);
                self.last = first_read;
            }
        }
    }

    /// Like [`seed_from_first_read`](Self::seed_from_first_read), but keeps `initial` (or falls
    /// back to `fallback()` when `initial` is `None`) while `first_read` is empty — used for
    /// Wayland's `OutputWatch` when no output has reached its initial `done` boundary yet.
    #[cfg_attr(
        not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn seed_from_optional_first_read(
        &mut self,
        initial: Option<&[Display]>,
        first_read: Vec<Display>,
        fallback: impl FnOnce() -> Vec<Display>,
    ) {
        if first_read.is_empty() {
            self.last = initial.map_or_else(fallback, <[Display]>::to_vec);
            return;
        }
        self.seed_from_first_read(initial, first_read);
    }

    /// Output topology updates arrive directly on `rune-window`'s primary Wayland queue, so
    /// `OutputWatch` never needs to arm `wake_on_wayland_read` at rest.
    #[doc(hidden)] pub fn needs_wayland_wake(&self) -> bool {
        false
    }

    /// Output topology updates arrive directly on `rune-window`'s primary Wayland queue.
    #[doc(hidden)] pub fn has_pending_wayland_events(&self) -> bool {
        false
    }

    /// Driven from `Windows::about_to_wait` to dispatch Wayland output watch events and inspect
    /// X11's winit-cached monitor list without extra threads or roundtrips.
    #[doc(hidden)] pub fn poll(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        if self.hooks.is_empty() {
            #[cfg(all(target_os = "linux", feature = "x11"))]
            if !crate::window::is_wayland(event_loop)
                && crate::window::shell_hooks::desktop_pointer_has_active_subscribers()
            {
                let current = super::read(event_loop);
                super::remember(&current);
            }
            #[cfg(not(all(target_os = "linux", feature = "x11")))]
            let _ = event_loop;
            return;
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        match &mut self.platform {
            PlatformWatch::Wayland(watch) => {
                if watch.take_changed() {
                    let current = super::read_from_wayland_watch(event_loop, watch);
                    self.apply_snapshot(current);
                }
            }
            PlatformWatch::X11 => {
                let current = super::read(event_loop);
                self.apply_snapshot(current);
            }
            PlatformWatch::None => {}
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let _ = event_loop;
    }

    /// Driven from `WakeEvent::DisplaysChanged` (Windows / macOS) to re-query displays, refresh
    /// the synchronized primary-display metrics snapshot (even with zero `on_displays` hooks),
    /// and notify hooks of any removals, changes, or additions.
    #[doc(hidden)] pub fn refresh(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        #[cfg(target_os = "windows")]
        if let PlatformWatch::Win32(watch) = &self.platform {
            watch.clear_queued();
        }
        #[cfg(target_os = "macos")]
        if let PlatformWatch::MacOS(watch) = &self.platform {
            watch.clear_queued();
        }
        let current = super::read(event_loop);
        if self.hooks.is_empty() {
            super::remember(&current);
            self.last = current;
            return;
        }
        self.apply_snapshot(current);
    }

    /// Diffs `current` against `self.last`; when anything changed, updates `rune::displays()`
    /// first and invokes every registered hook with removals, then changes, then additions.
    #[doc(hidden)] pub fn apply_snapshot(&mut self, current: Vec<Display>) {
        let events = diff_displays(&self.last, &current);
        if events.is_empty() {
            return;
        }
        super::remember(&current);
        self.last = current;
        for event in &events {
            for hook in &mut self.hooks {
                hook(event, &self.last);
            }
        }
    }

    /// Tears down the platform watcher and drops all hooks strictly before `App::on_display_close`
    /// and before winit closes the native display connection.
    #[doc(hidden)] pub fn shutdown(&mut self) {
        self.platform = PlatformWatch::None;
        self.hooks.clear();
        self.started = false;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn test_with_hook(
        initial: Vec<Display>,
        hook: impl FnMut(&DisplayEvent, &[Display]) + 'static,
    ) -> Self {
        Self {
            hooks: vec![Box::new(hook)],
            last: initial,
            started: true,
            platform: PlatformWatch::None,
        }
    }

    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
    #[doc(hidden)] pub fn test_start_win32_without_hooks(wake: crate::runtime::Waker) -> Option<Self> {
        let watch = win32::Win32DisplayWatch::new(wake)?;
        Some(Self {
            hooks: Vec::new(),
            last: Vec::new(),
            started: true,
            platform: PlatformWatch::Win32(watch),
        })
    }

    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
    #[doc(hidden)] pub fn test_win32_hwnd(&self) -> Option<rune_win32::Win32::Foundation::HWND> {
        match &self.platform {
            PlatformWatch::Win32(watch) => Some(watch.hwnd()),
            PlatformWatch::None => None,
        }
    }

    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
    #[doc(hidden)] pub fn test_clear_win32_queued(&self) {
        if let PlatformWatch::Win32(watch) = &self.platform {
            watch.clear_queued();
        }
    }
}
