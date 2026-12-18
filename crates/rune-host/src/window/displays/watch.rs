//! Display change events (`DisplayEvent`) and cross-platform watcher backing `App::on_displays`.

use rune_core::fx::FxHashMap;

use crate::windows::Display;

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
#[doc(hidden)] pub mod macos;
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
    /// A connected display's geometry (including work area and macOS safe-area/auxiliary notch
    /// rects), scale, name, or primary status changed.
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

/// Extra per-display geometry sampled alongside [`Display`] for `App::on_displays` diffing
/// without adding fields to the public [`Display`] struct.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct DisplayGeometrySnapshot {
    pub work_area: ((i32, i32), (u32, u32)),
    pub safe_area: [f32; 4],
    pub auxiliary_top_left: Option<[f64; 4]>,
    pub auxiliary_top_right: Option<[f64; 4]>,
}

impl DisplayGeometrySnapshot {
    /// Captures `display`'s work area and (on macOS) safe-area and auxiliary notch rects.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn capture(display: &Display) -> Self {
        Self {
            work_area: display.work_area(),
            safe_area: display.safe_area(),
            auxiliary_top_left: display.auxiliary_top_left_area(),
            auxiliary_top_right: display.auxiliary_top_right_area(),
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

fn diff_displays_inner(
    previous: &[Display],
    previous_geometry: Option<&[DisplayGeometrySnapshot]>,
    current: &[Display],
    current_geometry: Option<&[DisplayGeometrySnapshot]>,
) -> Vec<DisplayEvent> {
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
    // 2. Changes for displays that stayed connected with updated properties or geometry.
    for (i, curr) in current.iter().enumerate() {
        if let Some(pi) = prev_index.get(&curr_keys[i]) {
            let geom_changed = match (previous_geometry, current_geometry) {
                (Some(pg), Some(cg)) => pg.get(pi) != cg.get(i),
                _ => false,
            };
            if display_changed(&previous[pi], curr) || geom_changed {
                events.push(DisplayEvent::Changed(curr.clone()));
            }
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

/// Computes the ordered display change events transitioning from `previous` to `current`:
/// removals first (in `previous` order), then changes (in `current` order), then additions
/// (in `current` order).
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn diff_displays(previous: &[Display], current: &[Display]) -> Vec<DisplayEvent> {
    diff_displays_inner(previous, None, current, None)
}

/// Like [`diff_displays`], also emitting [`DisplayEvent::Changed`] when a display's sampled
/// [`DisplayGeometrySnapshot`] (work area, macOS safe area, or auxiliary notch rects) changed.
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn diff_displays_with_geometry(
    previous: &[Display],
    previous_geometry: &[DisplayGeometrySnapshot],
    current: &[Display],
    current_geometry: &[DisplayGeometrySnapshot],
) -> Vec<DisplayEvent> {
    diff_displays_inner(previous, Some(previous_geometry), current, Some(current_geometry))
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
    #[doc(hidden)] pub last_geometry: Vec<DisplayGeometrySnapshot>,
    #[doc(hidden)] pub has_host_hooks: bool,
    #[doc(hidden)] pub started: bool,
    #[doc(hidden)] pub platform: PlatformWatch,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn capture_all(displays: &[Display]) -> Vec<DisplayGeometrySnapshot> {
    displays.iter().map(DisplayGeometrySnapshot::capture).collect()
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

    fn has_watchers(&self) -> bool {
        !self.hooks.is_empty() || self.has_host_hooks
    }

    /// Registers `hooks` and starts the platform display watch on the first registration
    /// (and unconditionally on Windows so `WM_DISPLAYCHANGE` always revalidates surfaces).
    #[doc(hidden)] pub fn add_hooks(
        &mut self,
        hooks: Vec<crate::app::OnDisplays>,
        event_loop: &winit::event_loop::ActiveEventLoop,
        initial: Option<&[Display]>,
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) -> Vec<DisplayEvent> {
        let had_watchers = self.has_watchers();
        self.hooks.extend(hooks);
        self.ensure_started(had_watchers, event_loop, initial, proxy)
    }

    /// Updates whether any live host (such as an overlay with `OverlaySpec::on_displays`, or a
    /// macOS window with `App::on_placement`) wants display-change notifications, starting the
    /// platform watcher on the first subscriber.
    #[doc(hidden)] pub fn sync_hosts(
        &mut self,
        hosts: &[Option<Box<dyn crate::window::AnyHost>>],
        event_loop: &winit::event_loop::ActiveEventLoop,
        initial: Option<&[Display]>,
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) -> Vec<DisplayEvent> {
        let had_watchers = self.has_watchers();
        self.has_host_hooks = hosts.iter().flatten().any(|h| !h.finished() && h.wants_display_watch());
        self.ensure_started(had_watchers, event_loop, initial, proxy)
    }

    fn ensure_started(
        &mut self,
        had_watchers: bool,
        event_loop: &winit::event_loop::ActiveEventLoop,
        initial: Option<&[Display]>,
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) -> Vec<DisplayEvent> {
        if !Self::should_start_platform(!self.has_watchers(), cfg!(target_os = "windows")) {
            return Vec::new();
        }
        if !self.started {
            self.started = true;
            self.start_platform(event_loop, initial, proxy)
        } else if !had_watchers && self.has_watchers() {
            let first_read = super::read(event_loop);
            self.seed_from_first_read(initial, first_read)
        } else {
            Vec::new()
        }
    }

    #[allow(clippy::needless_return)]
    fn start_platform(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        initial: Option<&[Display]>,
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) -> Vec<DisplayEvent> {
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
                    return self.seed_from_optional_first_read(initial, first_read, || super::collect(event_loop));
                }
                self.last = initial.map_or_else(|| super::collect(event_loop), <[Display]>::to_vec);
                self.last_geometry = capture_all(&self.last);
                return Vec::new();
            }
            self.platform = PlatformWatch::X11;
            let first_read = super::read(event_loop);
            return self.seed_from_first_read(initial, first_read);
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
            if self.has_watchers() {
                let first_read = super::read(event_loop);
                return self.seed_from_first_read(initial, first_read);
            }
            return Vec::new();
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
            return self.seed_from_first_read(initial, first_read);
        }
        #[cfg(not(any(
            target_os = "windows",
            target_os = "macos",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
        )))]
        {
            let _ = proxy;
            self.last = initial.map_or_else(|| super::collect(event_loop), <[Display]>::to_vec);
            self.last_geometry = capture_all(&self.last);
            Vec::new()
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
    ) -> Vec<DisplayEvent> {
        match initial {
            Some(initial) => {
                self.last = initial.to_vec();
                self.last_geometry = capture_all(&self.last);
                self.apply_snapshot(first_read)
            }
            None => {
                super::remember(&first_read);
                self.last_geometry = capture_all(&first_read);
                self.last = first_read;
                Vec::new()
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
    ) -> Vec<DisplayEvent> {
        if first_read.is_empty() {
            self.last = initial.map_or_else(fallback, <[Display]>::to_vec);
            self.last_geometry = capture_all(&self.last);
            return Vec::new();
        }
        self.seed_from_first_read(initial, first_read)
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
    #[doc(hidden)] pub fn poll(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) -> Vec<DisplayEvent> {
        if !self.has_watchers() {
            #[cfg(all(target_os = "linux", feature = "x11"))]
            if !crate::window::is_wayland(event_loop)
                && crate::window::shell_hooks::desktop_pointer_has_active_subscribers()
            {
                let current = super::read(event_loop);
                super::remember(&current);
            }
            #[cfg(not(all(target_os = "linux", feature = "x11")))]
            let _ = event_loop;
            return Vec::new();
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        match &mut self.platform {
            PlatformWatch::Wayland(watch) => {
                if watch.take_changed() {
                    let current = super::read_from_wayland_watch(event_loop, watch);
                    return self.apply_snapshot(current);
                }
            }
            PlatformWatch::X11 => {
                let current = super::read(event_loop);
                // Avoid per-wake synchronous `_NET_WORKAREA` XCB roundtrips when cached RandR
                // monitor metadata is unchanged.
                let events = diff_displays(&self.last, &current);
                if !events.is_empty() {
                    let geometry = capture_all(&current);
                    self.commit_snapshot(current, geometry, &events);
                    return events;
                }
            }
            PlatformWatch::None => {}
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let _ = event_loop;
        Vec::new()
    }

    /// Driven from `WakeEvent::DisplaysChanged` (Windows / macOS) to re-query displays, refresh
    /// the synchronized primary-display metrics snapshot (even with zero `on_displays` hooks),
    /// and notify hooks of any removals, changes, or additions.
    #[doc(hidden)] pub fn refresh(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) -> Vec<DisplayEvent> {
        #[cfg(target_os = "windows")]
        if let PlatformWatch::Win32(watch) = &self.platform {
            watch.clear_queued();
        }
        #[cfg(target_os = "macos")]
        if let PlatformWatch::MacOS(watch) = &self.platform {
            watch.clear_queued();
        }
        let current = super::read(event_loop);
        if !self.has_watchers() {
            super::remember(&current);
            self.last_geometry = capture_all(&current);
            self.last = current;
            return Vec::new();
        }
        self.apply_snapshot(current)
    }

    /// Diffs `current` (including sampled work area and macOS safe-area/auxiliary notch geometry)
    /// against `self.last`; when anything changed, updates `rune::displays()` first and invokes
    /// every registered hook with removals, then changes, then additions.
    #[doc(hidden)] pub fn apply_snapshot(&mut self, current: Vec<Display>) -> Vec<DisplayEvent> {
        let geometry = capture_all(&current);
        self.apply_snapshot_with_geometry(current, geometry)
    }

    /// Like [`apply_snapshot`](Self::apply_snapshot), using caller-supplied `current_geometry`
    /// snapshots (aligned 1:1 with `current`) instead of re-querying the OS.
    #[doc(hidden)] pub fn apply_snapshot_with_geometry(
        &mut self,
        current: Vec<Display>,
        current_geometry: Vec<DisplayGeometrySnapshot>,
    ) -> Vec<DisplayEvent> {
        let events = diff_displays_with_geometry(
            &self.last,
            &self.last_geometry,
            &current,
            &current_geometry,
        );
        if events.is_empty() {
            return events;
        }
        self.commit_snapshot(current, current_geometry, &events);
        events
    }

    fn commit_snapshot(
        &mut self,
        current: Vec<Display>,
        current_geometry: Vec<DisplayGeometrySnapshot>,
        events: &[DisplayEvent],
    ) {
        super::remember(&current);
        self.last = current;
        self.last_geometry = current_geometry;
        for event in events {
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
        self.last_geometry.clear();
        self.has_host_hooks = false;
        self.started = false;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn test_with_hook(
        initial: Vec<Display>,
        hook: impl FnMut(&DisplayEvent, &[Display]) + 'static,
    ) -> Self {
        let last_geometry = capture_all(&initial);
        Self {
            hooks: vec![Box::new(hook)],
            last: initial,
            last_geometry,
            has_host_hooks: false,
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
            last_geometry: Vec::new(),
            has_host_hooks: false,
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

/// Lazy zero-polling macOS observer for `NSWorkspaceActiveSpaceDidChangeNotification`, driving
/// `App::on_active_space`, `WindowSpec::on_active_space`, and `OverlaySpec::on_active_space`.
/// No-op on other platforms.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[doc(hidden)] pub struct ActiveSpaceWatch {
    #[doc(hidden)] pub started: bool,
    #[cfg(target_os = "macos")]
    platform: Option<macos::MacActiveSpaceWatch>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl ActiveSpaceWatch {
    #[doc(hidden)] pub fn sync(
        &mut self,
        hosts: &[Option<Box<dyn crate::window::AnyHost>>],
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
        self.sync_with(hosts, |this| this.start_platform(proxy));
    }

    #[doc(hidden)] pub fn sync_with(
        &mut self,
        hosts: &[Option<Box<dyn crate::window::AnyHost>>],
        start: impl FnOnce(&mut Self) -> bool,
    ) {
        let needed = hosts.iter().flatten().any(|h| !h.finished() && h.wants_active_space_watch());
        if !needed {
            self.shutdown();
            return;
        }
        if !self.started {
            self.started = start(self);
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    fn start_platform(
        &mut self,
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) -> bool {
        #[cfg(target_os = "macos")]
        {
            let wake_proxy = proxy.clone();
            let wake = std::sync::Arc::new(move || {
                wake_proxy.send_event(crate::window::WakeEvent::ActiveSpaceChanged).ok();
            });
            if let Some(watch) = macos::MacActiveSpaceWatch::new(wake) {
                self.platform = Some(watch);
                true
            } else {
                false
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    #[doc(hidden)] pub fn clear_queued(&self) {
        #[cfg(target_os = "macos")]
        if let Some(watch) = &self.platform {
            watch.clear_queued();
        }
    }

    #[doc(hidden)] pub fn shutdown(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.platform = None;
        }
        self.started = false;
    }
}
