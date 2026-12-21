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

    fn flags(&self) -> usize {
        let mut flags = 0;
        if self.diagram.is_some() { flags |= BIT_DIAGRAM; }
        if self.math.is_some() { flags |= BIT_MATH; }
        if self.inline_math.is_some() { flags |= BIT_INLINE_MATH; }
        flags
            | map_lang_bits(&self.fences, BIT_MERMAID_FENCE, BIT_MATH_FENCE, BIT_CUSTOM_FENCE)
            | map_lang_bits(
                &self.placeholders,
                BIT_MERMAID_PLACEHOLDER,
                BIT_MATH_PLACEHOLDER,
                BIT_CUSTOM_PLACEHOLDER,
            )
            | map_lang_bits(
                &self.lang_generations,
                BIT_EVER_MERMAID_LANG,
                BIT_EVER_MATH_LANG,
                BIT_EVER_CUSTOM_LANG,
            )
    }

    /// Publishes an already-applied registry update while the write lock is still held:
    /// records `lang_generations`, `HOOK_FLAGS`, and `ACTIVE_COUNT` first, then publishes
    /// `DIAGRAM_GENERATION` (when applicable) and `GENERATION` with `Ordering::Release`, so no
    /// concurrent reader can observe a bumped generation while the previous hook is still visible.
    fn publish(&mut self, langs: &[&str], diagram: bool) {
        self.generation = self.generation.wrapping_add(1);
        let gen_value = self.generation;
        for &lang in langs {
            self.lang_generations.insert(lang.to_owned(), gen_value);
        }
        HOOK_FLAGS.store(self.flags(), Ordering::Release);
        ACTIVE_COUNT.store(self.active_len(), Ordering::Release);
        if diagram {
            DIAGRAM_GENERATION.store(gen_value, Ordering::Release);
        }
        GENERATION.store(gen_value, Ordering::Release);
    }
}

const BIT_DIAGRAM: usize = 1 << 0;
const BIT_MATH: usize = 1 << 1;
const BIT_INLINE_MATH: usize = 1 << 2;
const BIT_MERMAID_FENCE: usize = 1 << 3;
const BIT_MATH_FENCE: usize = 1 << 4;
const BIT_CUSTOM_FENCE: usize = 1 << 5;
const BIT_MERMAID_PLACEHOLDER: usize = 1 << 6;
const BIT_MATH_PLACEHOLDER: usize = 1 << 7;
const BIT_CUSTOM_PLACEHOLDER: usize = 1 << 8;
// Sticky per-category bits derived from `lang_generations` (retained across uninstalls for cache
// invalidation, and cleared automatically if `lang_generations` is ever cleared).
const BIT_EVER_MERMAID_LANG: usize = 1 << 9;
const BIT_EVER_MATH_LANG: usize = 1 << 10;
const BIT_EVER_CUSTOM_LANG: usize = 1 << 11;
const STACK_LOWER_LEN: usize = 64;

static GLOBAL: OnceLock<RwLock<GlobalRenderers>> = OnceLock::new();
static HOOK_FLAGS: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_COUNT: AtomicUsize = AtomicUsize::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static DIAGRAM_GENERATION: AtomicU64 = AtomicU64::new(0);
static CLIENTS: Mutex<Vec<Weak<ClientState>>> = Mutex::new(Vec::new());

fn map_lang_bits<V>(map: &HashMap<String, V>, mermaid: usize, math: usize, custom: usize) -> usize {
    let all = mermaid | math | custom;
    let mut bits = 0;
    for key in map.keys() {
        bits |= match key.as_str() {
            "mermaid" => mermaid,
            "math" | "latex" => math,
            _ => custom,
        };
        if bits == all { break; }
    }
    bits
}

#[inline]
fn lang_bit(lang: &str, mermaid: usize, math: usize, custom: usize) -> usize {
    if lang.eq_ignore_ascii_case("mermaid") { mermaid }
    else if is_math_fence(Some(lang)) { math }
    else { custom }
}

#[inline]
fn hook_flags() -> usize { HOOK_FLAGS.load(Ordering::Acquire) }

#[inline]
fn is_global_poisoned() -> bool { GLOBAL.get().is_some_and(RwLock::is_poisoned) }

#[inline]
fn has_active_hook(mask: usize) -> bool { hook_flags() & mask != 0 && !is_global_poisoned() }

fn with_ascii_lower<R>(s: &str, f: impl FnOnce(&str) -> R) -> R {
    if !s.bytes().any(|b| b.is_ascii_uppercase()) {
        return f(s);
    }
    if s.len() <= STACK_LOWER_LEN {
        let mut buf = [0u8; STACK_LOWER_LEN];
        let slice = &mut buf[..s.len()];
        slice.copy_from_slice(s.as_bytes());
        slice.make_ascii_lowercase();
        if let Ok(lower) = std::str::from_utf8(slice) {
            return f(lower);
        }
    }
    f(&s.to_ascii_lowercase())
}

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
    let Some(lang) = lang else { return 0 };
    let needed = lang_bit(lang, BIT_EVER_MERMAID_LANG, BIT_EVER_MATH_LANG, BIT_EVER_CUSTOM_LANG);
    if hook_flags() & needed == 0 {
        return 0;
    }
    with_ascii_lower(lang, |key| {
        global()
            .read()
            .ok()
            .and_then(|guard| guard.lang_generations.get(key).copied())
            .unwrap_or(0)
    })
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
    let needed = lang_bit(lang, BIT_MERMAID_FENCE, BIT_MATH_FENCE, BIT_CUSTOM_FENCE);
    if hook_flags() & needed == 0 {
        return false;
    }
    with_ascii_lower(lang, |key| {
        global()
            .read()
            .ok()
            .is_some_and(|guard| guard.fences.contains_key(key))
    })
}

/// Whether a process-wide runtime diagram renderer (or `"mermaid"` fence renderer) is installed.
pub fn has_diagram_renderer() -> bool {
    has_active_hook(BIT_DIAGRAM | BIT_MERMAID_FENCE)
}

pub(in crate::markdown) fn has_diagram_hook() -> bool {
    has_active_hook(BIT_DIAGRAM | BIT_MERMAID_FENCE | BIT_MERMAID_PLACEHOLDER)
}

pub(in crate::markdown) fn has_global_code_hook(lang: Option<&str>) -> bool {
    let Some(lang) = lang else { return false };
    let flags = hook_flags();
    let is_math = is_math_fence(Some(lang));
    let (exact_mask, lookup_mask) = if is_math {
        (BIT_MATH | BIT_MATH_PLACEHOLDER, BIT_MATH_FENCE)
    } else if lang.eq_ignore_ascii_case("mermaid") {
        (BIT_MERMAID_FENCE | BIT_MERMAID_PLACEHOLDER, 0)
    } else {
        (0, BIT_CUSTOM_FENCE | BIT_CUSTOM_PLACEHOLDER)
    };
    if flags & exact_mask != 0 {
        return !is_global_poisoned();
    }
    if flags & lookup_mask == 0 {
        return false;
    }
    with_ascii_lower(lang, |key| {
        global().read().ok().is_some_and(|guard| {
            guard.fences.contains_key(key)
                || guard.placeholders.contains_key(key)
                || (is_math
                    && (guard.math.is_some()
                        || guard.placeholders.contains_key("math")
                        || guard.placeholders.contains_key("latex")))
        })
    })
}

/// Whether a process-wide runtime display-math renderer is installed.
pub fn has_math_renderer() -> bool {
    has_active_hook(BIT_MATH | BIT_MATH_FENCE)
}

/// Whether a process-wide runtime inline-math renderer is installed.
pub fn has_inline_math_renderer() -> bool {
    has_active_hook(BIT_INLINE_MATH)
}

pub(in crate::markdown) fn global_diagram_renderer() -> Option<SharedFenceRenderer> {
    if hook_flags() & (BIT_DIAGRAM | BIT_MERMAID_FENCE) == 0 {
        return None;
    }
    global()
        .read()
        .ok()
        .and_then(|guard| guard.diagram.clone().or_else(|| guard.fences.get("mermaid").cloned()))
}

pub(in crate::markdown) fn global_diagram_placeholder() -> Option<SharedFenceRenderer> {
    if hook_flags() & BIT_MERMAID_PLACEHOLDER == 0 {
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
    let math_mask = if open { BIT_MATH_FENCE } else { BIT_MATH_FENCE | BIT_MATH };
    let needed = lang_bit(lang, BIT_MERMAID_FENCE, math_mask, BIT_CUSTOM_FENCE);
    if hook_flags() & needed == 0 {
        return None;
    }
    let guard = global().read().ok()?;
    if !guard.fences.is_empty() {
        if let Some(f) = with_ascii_lower(lang, |key| guard.fences.get(key).cloned()) {
            return Some(f);
        }
    }
    if !open && is_math_fence(Some(lang)) {
        return guard.math.clone();
    }
    None
}

pub(in crate::markdown) fn global_code_placeholder(lang: &str) -> Option<SharedFenceRenderer> {
    let needed =
        lang_bit(lang, BIT_MERMAID_PLACEHOLDER, BIT_MATH_PLACEHOLDER, BIT_CUSTOM_PLACEHOLDER);
    if hook_flags() & needed == 0 {
        return None;
    }
    let guard = global().read().ok()?;
    if guard.placeholders.is_empty() {
        return None;
    }
    if let Some(f) = with_ascii_lower(lang, |key| guard.placeholders.get(key).cloned()) {
        return Some(f);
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
    if hook_flags() & BIT_INLINE_MATH == 0 {
        return None;
    }
    global()
        .read()
        .ok()
        .and_then(|guard| guard.inline_math.clone())
}