//! Deferred inspection of the presented frame's elements from a handler or `poll`.

use std::cell::Cell;
use std::rc::Rc;

use crate::el::{ElementsReadFn, FrameDamageReadFn, LinksReadFn, PickRead};
use crate::states::StateAccess;
use crate::{ElementInfo, FrameDamage, ShownLink, Tx};

/// Deferred callback for [`Tx::read_gpu_resources`] and [`Tx::read_gpu_resources_erased`].
#[doc(hidden)] pub type GpuResourcesReadFn =
    Box<dyn FnOnce(crate::states::States<'_>, Option<crate::render::GpuResourceUsage>, &mut Tx)>;

/// Cloneable handle wrapping a one-shot [`GpuResourcesReadFn`] stored in [`TxCold`].
#[derive(Clone)]
#[doc(hidden)] pub struct GpuResourcesRead {
    f: Rc<Cell<Option<GpuResourcesReadFn>>>,
}

impl GpuResourcesRead {
    #[doc(hidden)] pub fn new(f: GpuResourcesReadFn) -> Self {
        Self { f: Rc::new(Cell::new(Some(f))) }
    }

    #[doc(hidden)] pub fn take(&self) -> Option<GpuResourcesReadFn> {
        self.f.take()
    }
}

impl std::fmt::Debug for GpuResourcesRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GpuResourcesRead")
    }
}

impl Tx {
    /// Read every element of the last presented frame, as
    /// [`Runtime::elements`](crate::Runtime::elements) lists them. Runs `f` after this handler,
    /// before its view commit, like [`Tx::element_at`]. Nothing is built or copied when unused,
    /// and multiple calls in the same dispatch share one built list. Queries made by `f` itself
    /// wait until the next frame.
    ///
    /// ```
    /// use rune::{Color, Cx, El, Env, Runtime, Tx, el};
    ///
    /// #[derive(Default)]
    /// struct State { bordered: usize }
    ///
    /// fn view(_: &State, _: &mut Cx<State>) -> El {
    ///     el().key("card").size(80.0, 40.0).border(1.0, Color::WHITE).on_press(|_: &mut State, tx: &mut Tx| {
    ///         tx.read_elements(|s: &mut State, elements, _| {
    ///             s.bordered = elements.iter().filter(|e| e.border_color.is_some()).count();
    ///         });
    ///     })
    /// }
    ///
    /// let mut rt = Runtime::new(State::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// let (x, y) = rt.find("card").unwrap();
    /// rt.pointer_down(x, y);
    /// rt.pointer_up(x, y);
    /// rt.frame(0.0);
    /// assert_eq!(rt.state.bordered, 1);
    /// ```
    pub fn read_elements<S: 'static>(&mut self, f: impl FnOnce(&mut S, &[ElementInfo], &mut Tx) + 'static) {
        crate::el::used::mark_elements_read();
        let f: ElementsReadFn = Box::new(move |s, elements, tx| {
            if let Some(s) = s.cast::<S>() { f(s, elements, tx); }
        });
        self.cold_mut().pick_reads.push(PickRead::Elements { f: Rc::new(Cell::new(Some(f))) });
    }

    /// [`Self::read_elements`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can inspect presented elements without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn read_elements_erased(
        &mut self,
        f: impl FnOnce(StateAccess<'_>, &[ElementInfo], &mut Tx) + 'static,
    ) {
        crate::el::used::mark_elements_read();
        let f: ElementsReadFn = Box::new(move |s, elements, tx| f(StateAccess::new(s), elements, tx));
        self.cold_mut().pick_reads.push(PickRead::Elements { f: Rc::new(Cell::new(Some(f))) });
    }

    /// List the reachable inline links of the last presented frame whose `id` starts with
    /// `prefix`, as [`Runtime::links`](crate::Runtime::links) returns them.
    ///
    /// Runs `f` after this handler, before its view commit, like [`Self::read_elements`]. Nothing
    /// is computed when unused. Call [`Tx::live_only`] inside `f` when nothing the view reads
    /// changed so the read does not trigger a view commit. Queries made by `f` itself wait until
    /// the next frame.
    pub fn find_links<S: 'static>(
        &mut self,
        prefix: impl Into<String>,
        f: impl FnOnce(&mut S, Vec<ShownLink>, &mut Tx) + 'static,
    ) {
        let f: LinksReadFn = Box::new(move |s, links, tx| {
            if let Some(s) = s.cast::<S>() { f(s, links, tx); }
        });
        self.push_links_read(prefix.into(), f);
    }

    /// [`Self::find_links`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can inspect reachable inline links without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn find_links_erased(
        &mut self,
        prefix: impl Into<String>,
        f: impl FnOnce(StateAccess<'_>, Vec<ShownLink>, &mut Tx) + 'static,
    ) {
        let f: LinksReadFn = Box::new(move |s, links, tx| f(StateAccess::new(s), links, tx));
        self.push_links_read(prefix.into(), f);
    }

    #[inline(never)]
    fn push_links_read(&mut self, prefix: String, f: LinksReadFn) {
        self.cold_mut()
            .pick_reads
            .push(PickRead::Links { prefix, f: Rc::new(Cell::new(Some(f))) });
    }

    /// Read the last commit's rebuilt/repainted element paths and the last presented frame's
    /// damage rectangles, as [`Runtime::frame_damage`](crate::Runtime::frame_damage) returns them.
    /// Runs `f` after this handler, before its view commit, like [`Self::read_elements`]. Nothing
    /// is allocated per frame when unused, and multiple calls in the same dispatch share one
    /// snapshot. Queries made by `f` itself wait until the next frame.
    ///
    /// ```
    /// use rune::{Cx, El, Env, Runtime, Tx, el};
    ///
    /// #[derive(Default)]
    /// struct State { last_commit: u64, rebuilt: usize }
    ///
    /// fn view(_: &State, _: &mut Cx<State>) -> El {
    ///     el().key("card").size(80.0, 40.0).on_press(|_: &mut State, tx: &mut Tx| {
    ///         tx.read_frame_damage(|s: &mut State, dmg, _| {
    ///             s.last_commit = dmg.commit;
    ///             s.rebuilt = dmg.rebuilt.len();
    ///         });
    ///     })
    /// }
    ///
    /// let mut rt = Runtime::new(State::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// rt.click("card");
    /// assert!(rt.state.last_commit >= 1);
    /// assert!(rt.state.rebuilt >= 1);
    /// ```
    pub fn read_frame_damage<S: 'static>(&mut self, f: impl FnOnce(&mut S, &FrameDamage, &mut Tx) + 'static) {
        let f: FrameDamageReadFn = Box::new(move |s, damage, tx| {
            if let Some(s) = s.cast::<S>() { f(s, damage, tx); }
        });
        self.cold_mut().pick_reads.push(PickRead::FrameDamage { f: Rc::new(Cell::new(Some(f))) });
    }

    /// [`Self::read_frame_damage`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can inspect rebuild markers and presented damage without naming `S`.
    pub fn read_frame_damage_erased(
        &mut self,
        f: impl FnOnce(StateAccess<'_>, &FrameDamage, &mut Tx) + 'static,
    ) {
        let f: FrameDamageReadFn = Box::new(move |s, damage, tx| f(StateAccess::new(s), damage, tx));
        self.cold_mut().pick_reads.push(PickRead::FrameDamage { f: Rc::new(Cell::new(Some(f))) });
    }

    /// Read the renderer's current GPU texture and buffer byte totals broken down by
    /// [`GpuResourceKind`](crate::render::GpuResourceKind).
    ///
    /// On a live native GPU window, the host samples the renderer on demand right after this
    /// handler finishes and delivers `Some(usage)` without enabling per-frame residency tracking
    /// (`set_residency_tracking(true)`) or rebuilding the renderer. When no GPU renderer is
    /// attached (headless, CPU-first, `wasm32`, or after GPU loss), delivers the last cached
    /// snapshot if any, or `None`. Costs nothing on frames that do not call it.
    pub fn read_gpu_resources<S: 'static>(
        &mut self,
        f: impl FnOnce(&mut S, Option<crate::render::GpuResourceUsage>, &mut Tx) + 'static,
    ) {
        let f: GpuResourcesReadFn = Box::new(move |s, usage, tx| {
            if let Some(s) = s.cast::<S>() { f(s, usage, tx); }
        });
        self.cold_mut().gpu_resource_reads.push(GpuResourcesRead::new(f));
    }

    /// [`Self::read_gpu_resources`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can inspect GPU texture and buffer bytes without naming `S`.
    pub fn read_gpu_resources_erased(
        &mut self,
        f: impl FnOnce(StateAccess<'_>, Option<crate::render::GpuResourceUsage>, &mut Tx) + 'static,
    ) {
        let f: GpuResourcesReadFn = Box::new(move |s, usage, tx| f(StateAccess::new(s), usage, tx));
        self.cold_mut().gpu_resource_reads.push(GpuResourcesRead::new(f));
    }

    /// Releases the renderer's retained full-window partial-damage `"last frame"` texture without
    /// rebuilding the renderer or its pipelines.
    ///
    /// Useful when an app wants to reclaim the window-sized damage texture on demand (for example
    /// while occluded or idle). The next eligible partial-damage sequence recreates it lazily.
    pub fn release_damage_copy(&mut self) {
        self.cold_mut().release_damage_copy = true;
    }

    /// Requests a single post-frame cold-cache trim after closing a heavy view (such as a code
    /// viewer, diff review, or tab) without waiting for the idle rest timeout (`REST_AFTER`) or
    /// hitting the active stale text-layout ceiling (`STALE_BYTES`).
    ///
    /// Once the frame finishes committing and presenting, the host evicts unreferenced stale text
    /// layouts down to `512 KiB` and shrinks oversized `LayoutContext` scratch, flushes cold memo
    /// and parked virtual-list entries, runs registered companion `trim_unused` hooks, and trims
    /// spare GPU layer targets down to the warm floor—without disturbing mounted views or active
    /// animations.
    pub fn request_cold_trim(&mut self) {
        self.cold_mut().cold_trim = true;
    }

    /// Schedules a custom [`ShaderSpec`](crate::ShaderSpec) for immediate off-thread pipeline
    /// compilation on this window's or overlay's GPU renderer so it is ready in the shared device
    /// cache before first display.
    ///
    /// Deduplicated by content hash and remembered across renderer re-attachment (such as hidden
    /// overlays that release their GPU). Ignored on `wasm32`.
    pub fn prewarm_shader(&mut self, spec: impl Into<crate::ShaderSpec>) {
        self.prewarm_shader_inner(spec.into());
    }

    fn prewarm_shader_inner(&mut self, spec: crate::ShaderSpec) {
        crate::el::used::mark_shader();
        self.cold_mut().prewarm_shaders.push(spec);
    }

    /// Schedules custom [`ShaderSpec`](crate::ShaderSpec)s for immediate off-thread pipeline
    /// compilation on this window's or overlay's GPU renderer, like [`Self::prewarm_shader`].
    /// Ignored on `wasm32`.
    pub fn prewarm_shaders(&mut self, specs: impl IntoIterator<Item = crate::ShaderSpec>) {
        crate::el::used::mark_shader();
        self.cold_mut().prewarm_shaders.extend(specs);
    }

    /// Captures the last laid-out frame as a static `[data-rune-static]` HTML and CSS first-frame
    /// snapshot matching [`Runtime::snapshot_static_html`](crate::Runtime::snapshot_static_html)
    /// and CLI `--html` output, without mutating layout, scroll, or animations.
    ///
    /// Runs `f` synchronously right after this handler (including inside
    /// [`App::on_quit`](crate::App::on_quit) / web `pagehide`), before its view commit. Call
    /// [`Tx::live_only`] inside `f` when persisting the snapshot without changing view state so
    /// no extra view rebuild is triggered.
    ///
    /// Requires the `static-html-snapshot` Cargo feature on `rune` (implied by `default`,
    /// `headless`, `devtools`, and `tooling`, and independent of `a11y-tree`). Otherwise, `f`
    /// receives `Err(StaticHtmlError::FeatureDisabled)`.
    pub fn snapshot_static_html<S: 'static>(
        &mut self,
        opts: crate::StaticHtmlOptions,
        f: impl FnOnce(&mut S, Result<crate::StaticHtmlSnapshot, crate::StaticHtmlError>, &mut Tx) + 'static,
    ) {
        let f: crate::runtime::web_export::StaticHtmlReadFn = Box::new(move |s, snap, tx| {
            if let Some(s) = s.cast::<S>() { f(s, snap, tx); }
        });
        self.push_static_html_read(opts, f);
    }

    /// [`Self::snapshot_static_html`] delivering the active state via [`StateAccess`] so
    /// non-generic handlers can capture a static HTML snapshot without naming `S`.
    pub fn snapshot_static_html_erased(
        &mut self,
        opts: crate::StaticHtmlOptions,
        f: impl FnOnce(StateAccess<'_>, Result<crate::StaticHtmlSnapshot, crate::StaticHtmlError>, &mut Tx) + 'static,
    ) {
        let f: crate::runtime::web_export::StaticHtmlReadFn =
            Box::new(move |s, snap, tx| f(StateAccess::new(s), snap, tx));
        self.push_static_html_read(opts, f);
    }

    fn push_static_html_read(
        &mut self,
        opts: crate::StaticHtmlOptions,
        f: crate::runtime::web_export::StaticHtmlReadFn,
    ) {
        crate::el::used::mark_static_html_snapshot();
        self.cold_mut()
            .pick_reads
            .push(PickRead::StaticHtml { opts, f: Rc::new(Cell::new(Some(f))) });
    }
}
