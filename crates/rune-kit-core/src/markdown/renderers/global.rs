//! Process-wide runtime registry and waker client for lazily loaded Markdown diagram, math, and
//! custom fence renderers.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

use rune::{El, InlineImage, Waker};

use super::{
    FenceContext, InlineMathContext, SharedFenceRenderer, SharedInlineMathRenderer, is_math_fence,
};

#[derive(Default)]
struct GlobalRenderers {
    diagram: Option<SharedFenceRenderer>,
    math: Option<SharedFenceRenderer>,
    inline_math: Option<SharedInlineMathRenderer>,
    fences: HashMap<String, SharedFenceRenderer>,
    placeholders: HashMap<String, SharedFenceRenderer>,
    lang_generations: HashMap<String, u64>,
    generation: u64,
}

impl GlobalRenderers {
    fn active_len(&self) -> usize {
        usize::from(self.diagram.is_some())
            + usize::from(self.math.is_some())
            + usize::from(self.inline_math.is_some())
            + self.fences.len()
            + self.placeholders.len()
    }

    /// Publishes an already-applied registry update while the write lock is still held:
    /// records `lang_generations` and `ACTIVE_COUNT` first, then publishes `DIAGRAM_GENERATION`
    /// (when applicable) and `GENERATION` with `Ordering::Release`, so no concurrent reader can
    /// observe a bumped generation while the previous hook is still visible.
    fn publish(&mut self, langs: &[&str], diagram: bool) {
        self.generation = self.generation.wrapping_add(1);
        let gen_value = self.generation;
        for &lang in langs {
            self.lang_generations.insert(lang.to_owned(), gen_value);
        }
        ACTIVE_COUNT.store(self.active_len(), Ordering::Release);
        if diagram {
            DIAGRAM_GENERATION.store(gen_value, Ordering::Release);
        }
        GENERATION.store(gen_value, Ordering::Release);
    }
}

static GLOBAL: OnceLock<RwLock<GlobalRenderers>> = OnceLock::new();
static ACTIVE_COUNT: AtomicUsize = AtomicUsize::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static DIAGRAM_GENERATION: AtomicU64 = AtomicU64::new(0);
static CLIENTS: Mutex<Vec<Weak<ClientState>>> = Mutex::new(Vec::new());

fn global() -> &'static RwLock<GlobalRenderers> {
    GLOBAL.get_or_init(|| RwLock::new(GlobalRenderers::default()))
}

#[derive(Default)]
struct ClientState {
    waker: Mutex<Option<Waker>>,
    seen: AtomicU64,
}

/// Per-window watcher notified whenever a process-wide runtime Markdown renderer is installed or
/// uninstalled, so open documents can invalidate and redraw their fences.
pub struct RendererClient(Arc<ClientState>);

impl Default for RendererClient {
    fn default() -> Self {
        let state = Arc::new(ClientState::default());
        state.seen.store(GENERATION.load(Ordering::Acquire), Ordering::Relaxed);
        if let Ok(mut list) = CLIENTS.lock() {
            list.retain(|c| c.strong_count() > 0);
            list.push(Arc::downgrade(&state));
        }
        Self(state)
    }
}

impl RendererClient {
    /// Creates a new watcher synced to the current [`renderer_generation`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a window [`Waker`] called whenever runtime Markdown renderers change.
    pub fn set_waker(&self, waker: Waker) {
        if let Ok(mut slot) = self.0.waker.lock() {
            *slot = Some(waker);
        }
    }

    /// Returns `true` once after any runtime renderer install or uninstall since the last call.
    pub fn changed(&self) -> bool {
        let now = GENERATION.load(Ordering::Acquire);
        self.0.seen.swap(now, Ordering::AcqRel) != now
    }
}

fn wake_clients() {
    let clients: Vec<Arc<ClientState>> = CLIENTS
        .lock()
        .map(|list| list.iter().filter_map(Weak::upgrade).collect())
        .unwrap_or_default();
    for client in clients {
        let waker = client.waker.lock().ok().and_then(|w| w.clone());
        if let Some(w) = waker {
            w();
        }
    }
}

/// Monotonic generation bumped on every process-wide runtime renderer install or uninstall.
#[inline]
pub fn renderer_generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

#[inline]
pub(in crate::markdown) fn diagram_generation() -> u64 {
    DIAGRAM_GENERATION.load(Ordering::Acquire)
}

#[inline]
pub(in crate::markdown) fn has_any_global_renderer() -> bool {
    ACTIVE_COUNT.load(Ordering::Acquire) != 0
}

pub(in crate::markdown) fn lang_generation(lang: Option<&str>) -> u64 {
    if GENERATION.load(Ordering::Acquire) == 0 {
        return 0;
    }
    let Some(lang) = lang else { return 0 };
    let key = lang.to_ascii_lowercase();
    global()
        .read()
        .ok()
        .and_then(|guard| guard.lang_generations.get(&key).copied())
        .unwrap_or(0)
}

/// Installs a process-wide runtime renderer for fenced code blocks tagged `lang` (ASCII
/// case-insensitive), bumps [`renderer_generation`], and wakes registered [`RendererClient`]s.
pub fn install_fence(
    lang: impl Into<String>,
    renderer: impl Fn(&str, &FenceContext<'_>) -> Option<El> + Send + Sync + 'static,
) {
    let key = lang.into().to_ascii_lowercase();
    let is_diagram = key == "mermaid";
    let updated = global().write().ok().is_some_and(|mut guard| {
        guard.fences.insert(key.clone(), Arc::new(renderer));
        guard.publish(&[key.as_str()], is_diagram);
        true
    });
    if updated {
        wake_clients();
    }
}

/// Removes the process-wide runtime fence renderer for `lang`, returning `true` if one was
/// installed.
pub fn uninstall_fence(lang: &str) -> bool {
    let key = lang.to_ascii_lowercase();
    let is_diagram = key == "mermaid";
    let removed = global().write().ok().is_some_and(|mut guard| {
        let had = guard.fences.remove(&key).is_some();
        if had {
            guard.publish(&[key.as_str()], is_diagram);
        }
        had
    });
    if removed {
        wake_clients();
    }
    removed
}

/// Installs a process-wide placeholder rendered for `lang` fences while no renderer for `lang` is
/// installed yet.
pub fn install_fence_placeholder(
    lang: impl Into<String>,
    placeholder: impl Fn(&str, &FenceContext<'_>) -> Option<El> + Send + Sync + 'static,
) {
    let key = lang.into().to_ascii_lowercase();
    let is_diagram = key == "mermaid";
    let updated = global().write().ok().is_some_and(|mut guard| {
        guard.placeholders.insert(key.clone(), Arc::new(placeholder));
        guard.publish(&[key.as_str()], is_diagram);
        true
    });
    if updated {
        wake_clients();
    }
}

/// Removes the process-wide placeholder for `lang`, returning `true` if one was installed.
pub fn uninstall_fence_placeholder(lang: &str) -> bool {
    let key = lang.to_ascii_lowercase();
    let is_diagram = key == "mermaid";
    let removed = global().write().ok().is_some_and(|mut guard| {
        let had = guard.placeholders.remove(&key).is_some();
        if had {
            guard.publish(&[key.as_str()], is_diagram);
        }
        had
    });
    if removed {
        wake_clients();
    }
    removed
}

/// Installs a process-wide runtime diagram renderer for ```` ```mermaid ```` fences, bumps
/// [`renderer_generation`], and wakes registered [`RendererClient`]s.
pub fn install_diagram_renderer(
    renderer: impl Fn(&str, &FenceContext<'_>) -> Option<El> + Send + Sync + 'static,
) {
    let updated = global().write().ok().is_some_and(|mut guard| {
        guard.diagram = Some(Arc::new(renderer));
        guard.publish(&["mermaid"], true);
        true
    });
    if updated {
        wake_clients();
    }
}

/// Removes the process-wide runtime diagram renderer, returning `true` if one was installed.
pub fn uninstall_diagram_renderer() -> bool {
    let removed = global().write().ok().is_some_and(|mut guard| {
        let had = guard.diagram.take().is_some();
        if had {
            guard.publish(&["mermaid"], true);
        }
        had
    });
    if removed {
        wake_clients();
    }
    removed
}

/// Installs a process-wide runtime display-math renderer for closed ```` ```math ````,
/// ```` ```latex ````, and `$$…$$` display equations, bumps [`renderer_generation`], and wakes
/// registered [`RendererClient`]s.
pub fn install_math_renderer(
    renderer: impl Fn(&str, &FenceContext<'_>) -> Option<El> + Send + Sync + 'static,
) {
    let updated = global().write().ok().is_some_and(|mut guard| {
        guard.math = Some(Arc::new(renderer));
        guard.publish(&["math", "latex"], false);
        true
    });
    if updated {
        wake_clients();
    }
}

/// Removes the process-wide runtime display-math renderer, returning `true` if one was installed.
pub fn uninstall_math_renderer() -> bool {
    let removed = global().write().ok().is_some_and(|mut guard| {
        let had = guard.math.take().is_some();
        if had {
            guard.publish(&["math", "latex"], false);
        }
        had
    });
    if removed {
        wake_clients();
    }
    removed
}

/// Installs a process-wide runtime inline-math renderer for `$…$`, `\(…\)`, and inline `$$…$$`
/// spans, bumps [`renderer_generation`], and wakes registered [`RendererClient`]s.
pub fn install_inline_math_renderer(
    renderer: impl Fn(&str, &InlineMathContext<'_>) -> Option<InlineImage> + Send + Sync + 'static,
) {
    let updated = global().write().ok().is_some_and(|mut guard| {
        guard.inline_math = Some(Arc::new(renderer));
        guard.publish(&[], false);
        true
    });
    if updated {
        wake_clients();
    }
}

/// Removes the process-wide runtime inline-math renderer, returning `true` if one was installed.
pub fn uninstall_inline_math_renderer() -> bool {
    let removed = global().write().ok().is_some_and(|mut guard| {
        let had = guard.inline_math.take().is_some();
        if had {
            guard.publish(&[], false);
        }
        had
    });
    if removed {
        wake_clients();
    }
    removed
}

/// Whether a process-wide fence renderer is currently installed for `lang`.
pub fn has_fence_renderer(lang: &str) -> bool {
    if !has_any_global_renderer() {
        return false;
    }
    let key = lang.to_ascii_lowercase();
    global()
        .read()
        .ok()
        .is_some_and(|guard| guard.fences.contains_key(&key))
}

/// Whether a process-wide runtime diagram renderer (or `"mermaid"` fence renderer) is installed.
pub fn has_diagram_renderer() -> bool {
    if !has_any_global_renderer() {
        return false;
    }
    global()
        .read()
        .ok()
        .is_some_and(|guard| guard.diagram.is_some() || guard.fences.contains_key("mermaid"))
}

pub(in crate::markdown) fn has_diagram_hook() -> bool {
    if !has_any_global_renderer() {
        return false;
    }
    global().read().ok().is_some_and(|guard| {
        guard.diagram.is_some()
            || guard.fences.contains_key("mermaid")
            || guard.placeholders.contains_key("mermaid")
    })
}

pub(in crate::markdown) fn has_global_code_hook(lang: Option<&str>) -> bool {
    if !has_any_global_renderer() {
        return false;
    }
    let Some(lang) = lang else { return false };
    let key = lang.to_ascii_lowercase();
    global().read().ok().is_some_and(|guard| {
        guard.fences.contains_key(&key)
            || guard.placeholders.contains_key(&key)
            || (is_math_fence(Some(lang))
                && (guard.math.is_some()
                    || guard.placeholders.contains_key("math")
                    || guard.placeholders.contains_key("latex")))
    })
}

/// Whether a process-wide runtime display-math renderer is installed.
pub fn has_math_renderer() -> bool {
    if !has_any_global_renderer() {
        return false;
    }
    global().read().ok().is_some_and(|guard| {
        guard.math.is_some()
            || guard.fences.contains_key("math")
            || guard.fences.contains_key("latex")
    })
}

/// Whether a process-wide runtime inline-math renderer is installed.
pub fn has_inline_math_renderer() -> bool {
    if !has_any_global_renderer() {
        return false;
    }
    global()
        .read()
        .ok()
        .is_some_and(|guard| guard.inline_math.is_some())
}

pub(in crate::markdown) fn global_diagram_renderer() -> Option<SharedFenceRenderer> {
    if !has_any_global_renderer() {
        return None;
    }
    global()
        .read()
        .ok()
        .and_then(|guard| guard.diagram.clone().or_else(|| guard.fences.get("mermaid").cloned()))
}

pub(in crate::markdown) fn global_diagram_placeholder() -> Option<SharedFenceRenderer> {
    if !has_any_global_renderer() {
        return None;
    }
    global()
        .read()
        .ok()
        .and_then(|guard| guard.placeholders.get("mermaid").cloned())
}

pub(in crate::markdown) fn global_code_renderer(
    lang: &str,
    open: bool,
) -> Option<SharedFenceRenderer> {
    if !has_any_global_renderer() {
        return None;
    }
    let guard = global().read().ok()?;
    if !guard.fences.is_empty() {
        let key = lang.to_ascii_lowercase();
        if let Some(f) = guard.fences.get(&key) {
            return Some(Arc::clone(f));
        }
    }
    if !open && is_math_fence(Some(lang)) {
        return guard.math.clone();
    }
    None
}

pub(in crate::markdown) fn global_code_placeholder(lang: &str) -> Option<SharedFenceRenderer> {
    if !has_any_global_renderer() {
        return None;
    }
    let guard = global().read().ok()?;
    if guard.placeholders.is_empty() {
        return None;
    }
    let key = lang.to_ascii_lowercase();
    if let Some(f) = guard.placeholders.get(&key) {
        return Some(Arc::clone(f));
    }
    if is_math_fence(Some(lang)) {
        return guard
            .placeholders
            .get("math")
            .or_else(|| guard.placeholders.get("latex"))
            .cloned();
    }
    None
}

pub(in crate::markdown) fn global_inline_math_renderer() -> Option<SharedInlineMathRenderer> {
    if !has_any_global_renderer() {
        return None;
    }
    global()
        .read()
        .ok()
        .and_then(|guard| guard.inline_math.clone())
}