//! Demand-driven trigger for web's full Inter faces (`FILES`).
//!
//! When a web build with `embedded-sans` registers the bundled cut-Inter faces as a fallback
//! (because the app did not supply its own `"Inter"`), full Inter faces are fetched after Frame 1
//! only once shaped text actually uses a cut-Inter face or falls through to any other face
//! (another registered font, `.notdef`, or `platform_face`) on a run whose explicit un-suffixed
//! family names `"Inter"`.

#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"),
    any(test, feature = "test-hooks"),
))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"),
    any(test, feature = "test-hooks"),
))]
use std::sync::{Arc, Mutex};
#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"),
    any(test, feature = "test-hooks"),
))]
use std::ops::ControlFlow;

use crate::fonts::FontState;
use crate::fonts::shaped_runs::ShapedLayoutRuns;

/// Callback invoked when bundled cut-Inter demand latches after the web host is ready to fetch.
#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"),
    any(test, feature = "test-hooks"),
))]
#[doc(hidden)]
pub type EmbeddedInterFetcher = Arc<dyn Fn() + Send + Sync>;

/// One-shot demand latch and optional post-Frame-1 fetch hook for the bundled cut-Inter faces.
#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"),
    any(test, feature = "test-hooks"),
))]
pub struct EmbeddedInterDemand {
    requested: AtomicBool,
    fetcher: Mutex<Option<EmbeddedInterFetcher>>,
}

#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"),
    any(test, feature = "test-hooks"),
))]
impl EmbeddedInterDemand {
    pub const fn new() -> Self {
        Self {
            requested: AtomicBool::new(false),
            fetcher: Mutex::new(None),
        }
    }

    #[inline]
    pub fn is_requested(&self) -> bool {
        self.requested.load(Ordering::Relaxed)
    }

    /// Latches demand once. Returns `true` on the first transition and invokes any installed
    /// fetch hook outside the lock.
    pub fn request(&self) -> bool {
        if self
            .requested
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return false;
        }
        let hook = self.fetcher.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(hook) = hook {
            hook();
        }
        true
    }

    /// Installs `hook` for late demand, or invokes it immediately outside the lock when demand
    /// already latched during Frame 1.
    pub fn set_fetcher(&self, hook: EmbeddedInterFetcher) {
        let already_requested = {
            let mut slot = self.fetcher.lock().unwrap_or_else(|e| e.into_inner());
            *slot = Some(Arc::clone(&hook));
            self.requested.load(Ordering::Acquire)
        };
        if already_requested {
            hook();
        }
    }
}

/// Process-wide demand latch for the bundled cut-Inter faces on web.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"))]
static EMBEDDED_INTER: EmbeddedInterDemand = EmbeddedInterDemand::new();

/// The full faces' files, which a web build serves beside its `app.js`.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"))]
#[doc(hidden)]
pub const FILES: &[&str] = &["Inter-Regular.ttf", "Inter-Medium.ttf", "Inter-SemiBold.ttf"];

/// Latches demand for the full Inter faces once shaped text uses cut-Inter or names Inter.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"))]
pub fn request_embedded_inter() -> bool {
    EMBEDDED_INTER.request()
}

/// Installs the post-Frame-1 fetch hook invoked when cut-Inter demand latches (or immediately
/// if demand already latched during Frame 1).
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"))]
#[doc(hidden)]
pub fn set_embedded_inter_fetcher(hook: EmbeddedInterFetcher) {
    EMBEDDED_INTER.set_fetcher(hook);
}

/// Whether shaped text has demanded the full Inter faces.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"))]
#[doc(hidden)]
pub fn embedded_inter() -> bool {
    EMBEDDED_INTER.is_requested()
}

impl FontState {
    /// Inspects a freshly shaped `layout` and latches full-Inter demand if any visible run used a
    /// bundled cut-Inter face or fell through to any other face while the caller explicitly named
    /// `"Inter"`.
    #[cfg(any(
        all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"),
        any(test, feature = "test-hooks"),
    ))]
    pub fn check_embedded_inter_demand(
        &self,
        layout: &impl ShapedLayoutRuns,
        text: &str,
        style: rune_core::tok::TextStyle,
        spans: &[rune_text_types::Span],
        flat_styles: &[rune_text_types::SpanStyle],
    ) {
        if !self.has_embedded_inter {
            return;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(local) = self.local_embedded_inter.as_deref() {
            if !local.is_requested()
                && self.layout_demands_embedded_inter(layout, text, style, spans, flat_styles)
            {
                local.request();
            }
            return;
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"))]
        {
            if self.isolated || embedded_inter() {
                return;
            }
            if self.layout_demands_embedded_inter(layout, text, style, spans, flat_styles) {
                request_embedded_inter();
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans")))]
        {
            let _ = (layout, text, style, spans, flat_styles);
        }
    }

    #[cfg(not(any(
        all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"),
        any(test, feature = "test-hooks"),
    )))]
    #[inline]
    pub fn check_embedded_inter_demand(
        &self,
        _layout: &impl ShapedLayoutRuns,
        _text: &str,
        _style: rune_core::tok::TextStyle,
        _spans: &[rune_text_types::Span],
        _flat_styles: &[rune_text_types::SpanStyle],
    ) {
    }

    #[cfg(any(
        all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"),
        any(test, feature = "test-hooks"),
    ))]
    fn layout_demands_embedded_inter(
        &self,
        layout: &impl ShapedLayoutRuns,
        text: &str,
        style: rune_core::tok::TextStyle,
        spans: &[rune_text_types::Span],
        flat_styles: &[rune_text_types::SpanStyle],
    ) -> bool {
        if text.is_empty() {
            return false;
        }
        let mut demanded = false;
        layout.for_each_visible_run(|range, _font_size, blob, _index| {
            if crate::fonts::default_fonts::is_embedded_inter_blob_id(blob.id()) {
                demanded = true;
                return ControlFlow::Break(());
            }
            // Run resolved to a non-Inter face (another registered font such as bundled
            // IBM Plex Mono, `.notdef`, or web `platform_face`): promote to full Inter
            // whenever the caller's explicit un-suffixed family names `"Inter"`.
            if !range.is_empty()
                && range.start < text.len()
                && self.explicit_family_names_inter(range.start, style, spans, flat_styles)
            {
                demanded = true;
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        });
        demanded
    }

    #[cfg(any(
        all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"),
        any(test, feature = "test-hooks"),
    ))]
    fn slot_names_inter(&self, mono: bool) -> bool {
        if !mono {
            return css_list_names_inter(&self.families.0);
        }
        if css_list_names_inter(&self.families.1) {
            return true;
        }
        !cfg!(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))
            && self.slot_system_mono[1]
            && self.system_mono.as_deref().unwrap_or_default().is_empty()
            && !crate::fonts::css::FontFamilyName::parse_css_list(&self.families.1)
                .flatten()
                .any(|f| matches!(f, crate::fonts::css::FontFamilyName::Named(_)))
            && css_list_names_inter(&self.families.0)
    }

    #[cfg(any(
        all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"),
        any(test, feature = "test-hooks"),
    ))]
    fn explicit_family_names_inter(
        &self,
        at: usize,
        style: rune_core::tok::TextStyle,
        spans: &[rune_text_types::Span],
        flat_styles: &[rune_text_types::SpanStyle],
    ) -> bool {
        if let Some(span_family) = flat_styles
            .iter()
            .rfind(|s| {
                s.span_family().is_some()
                    && (s.start() as usize) <= at
                    && at < (s.end() as usize)
            })
            .and_then(rune_text_types::SpanStyle::span_family)
        {
            return match span_family {
                rune_text_types::SpanFamily::Sans => self.slot_names_inter(false),
                rune_text_types::SpanFamily::Mono | rune_text_types::SpanFamily::SystemMono => {
                    self.slot_names_inter(true)
                }
                rune_text_types::SpanFamily::Named(list) => css_list_names_inter(list),
            };
        }
        if spans.iter().any(|s| {
            s.mono && s.start < s.end && (s.start as usize) <= at && at < (s.end as usize)
        }) {
            return self.slot_names_inter(true);
        }
        match style.family {
            rune_core::tok::Family::Sans => self.slot_names_inter(false),
            rune_core::tok::Family::Mono | rune_core::tok::Family::SystemMono => {
                self.slot_names_inter(true)
            }
            rune_core::tok::Family::Named(list) => css_list_names_inter(list),
        }
    }
}

#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"),
    any(test, feature = "test-hooks"),
))]
fn css_list_names_inter(list: &str) -> bool {
    list.trim().eq_ignore_ascii_case("Inter")
        || crate::fonts::css::FontFamilyName::parse_css_list(list)
            .flatten()
            .any(|f| matches!(f, crate::fonts::css::FontFamilyName::Named(name) if name.eq_ignore_ascii_case("Inter")))
}
