//! Synchronous web `<canvas>` target resolution (light DOM, recursive open `ShadowRoot`s, and
//! direct `HtmlCanvasElement` handles), live DOM-element duplicate tracking, and `<pre>` error
//! reporting.

use wasm_bindgen::JsCast;

use super::islands::PendingIsland;
use super::web_math;
use super::web_math::islands::IslandRegistry;

/// `NodeFilter.SHOW_ELEMENT` bitmask for `Document::createTreeWalker`.
const SHOW_ELEMENT: u32 = 1;

/// How a web app or island identifies the host `<canvas>` element to mount into.
pub(crate) enum CanvasTarget {
    ById(String),
    Element(web_sys::HtmlCanvasElement),
}

impl CanvasTarget {
    /// Extracts the canvas target from `app`, preferring a direct [`App::canvas`](crate::App::canvas)
    /// element over [`App::canvas_id`](crate::App::canvas_id).
    pub(crate) fn from_app<S: 'static>(app: &mut crate::App<S>) -> Option<Self> {
        if let Some(canvas) = app.canvas.take() {
            Some(Self::Element(canvas))
        } else {
            app.canvas_id.take().map(Self::ById)
        }
    }

    /// HTML `id` exposed through [`IslandHandle::canvas_id`](crate::IslandHandle::canvas_id)
    /// (empty string when an un-ID'd element is mounted directly).
    pub(crate) fn display_canvas_id(&self) -> String {
        match self {
            Self::ById(id) => id.clone(),
            Self::Element(el) => el.id(),
        }
    }

    /// Global string ID to claim in [`IslandRegistry`] (`Some` only for ID-based mounts; `None`
    /// for direct element mounts so multiple Web Components can reuse local IDs across separate
    /// shadow roots while live DOM identity prevents mounting the same node twice).
    pub(crate) fn registry_canvas_id(&self) -> Option<&str> {
        match self {
            Self::ById(id) => Some(id.as_str()),
            Self::Element(_) => None,
        }
    }

    /// Synchronously resolves and validates the target `<canvas>`, searching `document` first and
    /// then recursively across open `ShadowRoot`s when targeted by ID.
    pub(crate) fn resolve(&self) -> Result<web_sys::HtmlCanvasElement, String> {
        match self {
            Self::Element(canvas) => {
                if !canvas.is_connected() {
                    return Err(disconnected_error(&canvas.id()));
                }
                Ok(canvas.clone())
            }
            Self::ById(id) => {
                IslandRegistry::validate_canvas_id(id)?;
                let doc = web_sys::window()
                    .and_then(|w| w.document())
                    .ok_or_else(|| "browser document is unavailable".to_owned())?;
                if let Some(el) = doc.get_element_by_id(id) {
                    return match el.dyn_into::<web_sys::HtmlCanvasElement>() {
                        Ok(canvas) if canvas.is_connected() => Ok(canvas),
                        Ok(_) => Err(disconnected_error(id)),
                        Err(_) => Err(format!("element #{id} is not a <canvas>")),
                    };
                }
                find_in_open_shadow_roots(&doc, id)
            }
        }
    }
}

fn collect_child_shadows(
    doc: &web_sys::Document,
    root: &web_sys::Node,
    out: &mut Vec<web_sys::ShadowRoot>,
) {
    if let Some(el) = root.dyn_ref::<web_sys::Element>()
        && let Some(shadow) = el.shadow_root()
    {
        out.push(shadow);
    }
    let Ok(walker) = doc.create_tree_walker_with_what_to_show(root, SHOW_ELEMENT) else {
        return;
    };
    while let Ok(Some(node)) = walker.next_node() {
        if let Some(el) = node.dyn_ref::<web_sys::Element>()
            && let Some(shadow) = el.shadow_root()
        {
            out.push(shadow);
        }
    }
}

fn find_in_open_shadow_roots(
    doc: &web_sys::Document,
    id: &str,
) -> Result<web_sys::HtmlCanvasElement, String> {
    let mut queue: Vec<web_sys::ShadowRoot> = Vec::new();
    if let Some(root_el) = doc.document_element() {
        collect_child_shadows(doc, root_el.unchecked_ref::<web_sys::Node>(), &mut queue);
    }
    let mut canvases: Vec<web_sys::HtmlCanvasElement> = Vec::new();
    let mut saw_non_canvas = false;
    let mut idx = 0;
    while idx < queue.len() {
        let shadow = queue[idx].clone();
        idx += 1;
        if let Some(el) = shadow.get_element_by_id(id) {
            match el.dyn_into::<web_sys::HtmlCanvasElement>() {
                Ok(canvas) if canvas.is_connected() => {
                    if !canvases.iter().any(|existing| existing == &canvas) {
                        canvases.push(canvas);
                    }
                }
                Ok(_) => {}
                Err(_) => saw_non_canvas = true,
            }
        }
        collect_child_shadows(doc, shadow.unchecked_ref::<web_sys::Node>(), &mut queue);
    }
    match canvases.len() {
        1 => Ok(canvases.pop().expect("one matched canvas")),
        0 if saw_non_canvas => Err(format!("element #{id} is not a <canvas>")),
        0 => Err(format!(
            "canvas #{id} not found in document or any open shadow root (for closed shadow roots, pass the element via App::canvas, WebIsland::from_canvas, or rune::web::mount_canvas)"
        )),
        n => Err(format!(
            "canvas #{id} matched {n} canvases across open shadow roots; pass the element directly via App::canvas, WebIsland::from_canvas, or rune::web::mount_canvas"
        )),
    }
}

/// Error message when a target `<canvas>` is not connected to the document tree.
pub(super) fn disconnected_error(id: &str) -> String {
    if id.trim().is_empty() {
        "target <canvas> is not connected to the document (append it to the DOM or a connected shadow root before mounting)".into()
    } else {
        format!("canvas #{id} is not connected to the document (append it to the DOM or a connected shadow root before mounting)")
    }
}

/// Duplicate-mount error message formatted from a live `<canvas>` element.
pub(super) fn already_mounted_canvas(canvas: &web_sys::HtmlCanvasElement) -> String {
    let id = canvas.id();
    if id.trim().is_empty() {
        "canvas is already mounted by a Rune island".into()
    } else {
        format!("canvas #{id} is already mounted by a Rune island")
    }
}

/// Tracks live mounted DOM `<canvas>` elements by JS object identity (`===`) alongside
/// [`IslandRegistry`]'s string-ID checks so two mounts cannot claim the same `<canvas>` even when
/// it lacks an `id` or lives inside a `ShadowRoot`.
#[derive(Default)]
pub(super) struct MountedCanvases {
    primary: Option<web_sys::HtmlCanvasElement>,
    islands: Vec<(u64, web_sys::HtmlCanvasElement)>,
}

impl MountedCanvases {
    pub(super) fn new(primary: Option<web_sys::HtmlCanvasElement>) -> Self {
        Self { primary, islands: Vec::new() }
    }

    pub(super) fn has(&self, canvas: &web_sys::HtmlCanvasElement) -> bool {
        self.primary.as_ref().is_some_and(|p| p == canvas)
            || self.islands.iter().any(|(_, c)| c == canvas)
    }

    pub(super) fn register(&mut self, island_id: u64, canvas: web_sys::HtmlCanvasElement) -> Result<(), String> {
        if self.has(&canvas) {
            return Err(already_mounted_canvas(&canvas));
        }
        self.islands.push((island_id, canvas));
        Ok(())
    }

    pub(super) fn unregister(&mut self, island_id: u64) {
        self.islands.retain(|(id, _)| *id != island_id);
    }

    pub(super) fn retire_primary(&mut self) {
        self.primary = None;
    }

    pub(super) fn clear(&mut self) {
        self.primary = None;
        self.islands.clear();
    }
}

/// Pre-resolved startup shared-island target: optional global `canvas_id` (only for
/// `WebIsland::new`) paired with the live connected DOM `<canvas>`.
pub(super) type SharedTarget = (Option<String>, web_sys::HtmlCanvasElement);

/// Borrowed view of one canvas target inside an incoming island/window tree.
#[derive(Clone, Copy)]
pub(super) struct TargetRef<'a> {
    pub(super) registry_id: Option<&'a str>,
    pub(super) canvas: Option<&'a web_sys::HtmlCanvasElement>,
}

/// Synchronously resolves and validates every initial shared-state `WebIsland<S>` registered on
/// an `App<S>`, caching each resolved DOM `<canvas>` back onto the island so startup fails fast
/// before spawning or attaching to the browser event loop.
pub(super) fn resolve_initial_shared_islands<S: 'static>(
    islands: &mut [(crate::WebIsland<S>, crate::IslandHandle)],
) -> Result<Vec<SharedTarget>, String> {
    let mut out = Vec::with_capacity(islands.len());
    for (island, _) in islands.iter_mut() {
        let (target, registry_id) = if island.by_element {
            let el = island
                .canvas
                .as_ref()
                .and_then(crate::app::WebCanvas::clone_element)
                .ok_or_else(|| "web island <canvas> element is unavailable on this thread".to_owned())?;
            (CanvasTarget::Element(el), None)
        } else {
            (CanvasTarget::ById(island.canvas_id.clone()), Some(island.canvas_id.clone()))
        };
        let resolved = target.resolve()?;
        if !island.by_element {
            island.canvas = Some(crate::app::WebCanvas::new(resolved.clone()));
        }
        out.push((registry_id, resolved));
    }
    Ok(out)
}

/// Visits every canvas target in `island`'s entire subtree: its own root canvas, its initial
/// shared-state islands, and recursively all nested `extra_windows`.
pub(super) fn visit_island_tree<'a>(
    island: &'a PendingIsland,
    f: &mut impl FnMut(TargetRef<'a>) -> Result<(), String>,
) -> Result<(), String> {
    f(TargetRef {
        registry_id: island.registry_canvas_id.as_deref(),
        canvas: island.canvas.as_ref(),
    })?;
    for (registry_id, canvas) in &island.initial_shared_targets {
        f(TargetRef {
            registry_id: registry_id.as_deref(),
            canvas: Some(canvas),
        })?;
    }
    for extra in &island.extra_windows {
        visit_island_tree(extra, f)?;
    }
    Ok(())
}

/// Verifies synchronously that no two targets across `(primary, shared_targets, extras)` claim
/// the same global `canvas_id` or resolve to the same DOM `<canvas>` element.
pub(super) fn check_batch_duplicates<'a>(
    primary_id: Option<&'a str>,
    primary_canvas: Option<&'a web_sys::HtmlCanvasElement>,
    shared_targets: &'a [SharedTarget],
    extras: &'a [PendingIsland],
) -> Result<(), String> {
    let mut seen_ids: Vec<&'a str> = Vec::new();
    let mut seen_canvases: Vec<&'a web_sys::HtmlCanvasElement> = Vec::new();
    let mut record = |t: TargetRef<'a>| -> Result<(), String> {
        if let Some(id) = t.registry_id {
            IslandRegistry::validate_canvas_id(id)?;
            if seen_ids.contains(&id) {
                return Err(format!("canvas #{id} is already mounted by a Rune island"));
            }
            seen_ids.push(id);
        }
        if let Some(canvas) = t.canvas {
            if seen_canvases.iter().any(|existing| *existing == canvas) {
                return Err(already_mounted_canvas(canvas));
            }
            seen_canvases.push(canvas);
        }
        Ok(())
    };
    record(TargetRef { registry_id: primary_id, canvas: primary_canvas })?;
    for (registry_id, canvas) in shared_targets {
        record(TargetRef { registry_id: registry_id.as_deref(), canvas: Some(canvas) })?;
    }
    for extra in extras {
        visit_island_tree(extra, &mut record)?;
    }
    Ok(())
}

/// Reports `message` to the console, and on screen in a `<pre data-rune-error>` unless the app is
/// a `web_document` with `--html` static HTML (`[data-rune-static]`) or an inline island without a
/// target canvas. Fatal GPU fallback paths use [`error_with_options`] to also suppress the overlay
/// when the host handles `runegpufallback` or `App::on_gpu_fallback`.
pub(super) fn error(message: &str, target: Option<&web_sys::HtmlCanvasElement>, embedded: bool, document: bool) {
    error_with_options(message, target, embedded, document, false, false, false, false);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn error_with_options(
    message: &str,
    target: Option<&web_sys::HtmlCanvasElement>,
    embedded: bool,
    document: bool,
    fallback_prevented: bool,
    canvas_hidden_before: bool,
    canvas_hidden_after: bool,
    quitting: bool,
) {
    web_sys::console::error_1(&message.into());
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
    let has_static_html = document && doc.query_selector("[data-rune-static]").ok().flatten().is_some();
    if !web_math::gpu_recovery::should_show_error_overlay(web_math::gpu_recovery::ErrorOverlayContext {
        document,
        has_static_html,
        fallback_prevented,
        canvas_hidden_before,
        canvas_hidden_after,
        quitting,
    }) {
        return;
    }
    if let Ok(label) = doc.create_element("pre") {
        label.set_attribute("data-rune-error", "").ok();
        label.set_text_content(Some(message));
        if embedded {
            if let Some(canvas) = target
                && let Some(parent) = canvas.parent_node()
            {
                label.set_attribute("style", "margin:0;padding:16px;white-space:pre-wrap;background:Canvas;color:CanvasText;border:1px solid #444;border-radius:8px").ok();
                parent.insert_before(label.unchecked_ref(), Some(canvas.unchecked_ref())).ok();
            }
            return;
        }
        if let Some(body) = doc.body() {
            label.set_attribute("style", "position:fixed;inset:0;z-index:1;padding:24px;white-space:pre-wrap;background:Canvas;color:CanvasText").ok();
            body.append_child(&label).ok();
        }
    }
}