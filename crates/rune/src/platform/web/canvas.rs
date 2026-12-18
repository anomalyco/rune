//! Synchronous `<canvas>` lookup (including bounded open-shadow-root traversal), validation, and
//! startup conflict checks for the `wasm32` browser shell.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use wasm_bindgen::JsCast;

use crate::platform::target_hooks::ErasedWebApp;

use super::islands::PendingIsland;
use super::web_math::canvas::{
    self as math, CanvasLookupError, MAX_SHADOW_NODES, MAX_SHADOW_ROOTS, ResolvedCanvasKind,
};
use super::{islands, page};

static NEXT_CANVAS_KEY: AtomicU64 = AtomicU64::new(1);

/// Returns the internal `IslandRegistry` key for a canvas target.
pub(super) fn next_registry_key(canvas_id: &str, direct: bool) -> String {
    if direct || canvas_id.trim().is_empty() {
        let seq = NEXT_CANVAS_KEY.fetch_add(1, Ordering::Relaxed);
        math::registry_key_for_canvas(canvas_id, direct, seq)
    } else {
        canvas_id.to_owned()
    }
}

/// Formats the duplicate-mount error message for `display_id`.
pub(super) fn already_mounted(display_id: &str) -> String {
    math::already_mounted_message(display_id)
}

/// Looks up `id` in `doc` and (when absent from the light DOM) via bounded BFS across open shadow
/// roots. Returns `(element, truncated)`.
pub(super) fn find_element_by_id(
    doc: &web_sys::Document,
    id: &str,
) -> (Option<web_sys::Element>, bool) {
    if let Some(el) = doc.get_element_by_id(id) {
        return (Some(el), false);
    }
    enum SearchRoot<'a> {
        Document(&'a web_sys::Document),
        Shadow(web_sys::ShadowRoot),
    }
    let mut queue = VecDeque::new();
    queue.push_back(SearchRoot::Document(doc));
    math::find_in_open_shadow_roots(
        queue,
        MAX_SHADOW_ROOTS + 1,
        MAX_SHADOW_NODES,
        |root| match root {
            SearchRoot::Document(_) => None,
            SearchRoot::Shadow(sr) => sr.get_element_by_id(id),
        },
        |root, budget, out| {
            let nodes = match root {
                SearchRoot::Document(d) => d.query_selector_all("*").ok(),
                SearchRoot::Shadow(sr) => sr.query_selector_all("*").ok(),
            };
            let Some(nodes) = nodes else { return };
            let len = nodes.length();
            for i in 0..len {
                if !budget.visit_node() {
                    break;
                }
                if let Some(node) = nodes.get(i)
                    && let Ok(el) = node.dyn_into::<web_sys::Element>()
                    && let Some(sr) = el.shadow_root()
                {
                    out.push_back(SearchRoot::Shadow(sr));
                }
            }
        },
    )
}

/// Best-effort lookup of `<canvas id="…">` for error reporting (checks open shadow roots too).
pub(super) fn find_canvas_best_effort(id: &str) -> Option<web_sys::HtmlCanvasElement> {
    if math::validate_canvas_id(id).is_err() {
        return None;
    }
    let doc = web_sys::window().and_then(|w| w.document())?;
    let (el, _) = find_element_by_id(&doc, id);
    el.and_then(|e| e.dyn_into::<web_sys::HtmlCanvasElement>().ok())
}

/// Synchronously resolves `id` to a connected `HtmlCanvasElement`, checking open shadow roots.
pub(super) fn resolve_by_id(id: &str) -> Result<web_sys::HtmlCanvasElement, String> {
    math::validate_canvas_id(id).map_err(|e| e.message(id))?;
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return Err(CanvasLookupError::NoDocument.message(id));
    };
    let (found, truncated) = find_element_by_id(&doc, id);
    let (kind, canvas) = match found {
        None => (None, None),
        Some(el) => match el.dyn_into::<web_sys::HtmlCanvasElement>() {
            Ok(c) => (
                Some(ResolvedCanvasKind::Canvas {
                    connected: c.is_connected(),
                }),
                Some(c),
            ),
            Err(_) => (Some(ResolvedCanvasKind::OtherElement), None),
        },
    };
    math::validate_found_element(kind, truncated).map_err(|e| e.message(id))?;
    canvas.ok_or_else(|| CanvasLookupError::NotFound { truncated }.message(id))
}

/// Validates that a directly supplied `HtmlCanvasElement` is currently connected to the document.
pub(super) fn validate_direct(canvas: &web_sys::HtmlCanvasElement) -> Result<(), String> {
    let id = canvas.id();
    math::validate_direct_canvas(canvas.is_connected()).map_err(|e| e.message(&id))
}

/// Resolves and validates `app`'s primary canvas target synchronously. If `app` can attach as an
/// inline island on an already-running non-quitting page host, attaches it and returns `Ok(None)`;
/// otherwise returns `Ok(Some((app, primary_registry_key)))` for `PendingApp` startup.
pub(super) fn prepare_or_attach_inline(
    mut app: ErasedWebApp,
) -> Result<Option<(ErasedWebApp, Option<String>)>, String> {
    let target = if let Some(canvas) = &app.canvas {
        validate_direct(canvas)?;
        let display_id = app.canvas_id.clone().unwrap_or_else(|| canvas.id());
        let reg_key = next_registry_key(&display_id, true);
        Some((display_id, reg_key))
    } else if let Some(id) = app.canvas_id.clone() {
        let canvas = resolve_by_id(&id)?;
        app.canvas = Some(canvas);
        Some((id.clone(), id))
    } else {
        None
    };
    let Some((display_id, reg_key)) = target else {
        return Ok(Some((app, None)));
    };
    if app.web_inline
        && !app.document
        && page::can_attach_inline(
            Some(&reg_key),
            &display_id,
            app.canvas.as_ref(),
            true,
            false,
        )?
    {
        let window_key = app.explicit_window_key.clone().unwrap_or_else(|| {
            if display_id.trim().is_empty() {
                reg_key.clone()
            } else {
                display_id.clone()
            }
        });
        let control = crate::app::IslandControl::new(display_id.clone());
        let mut pending =
            islands::pending_from_erased(display_id, reg_key, window_key, app, control, true)?;
        validate_pending_tree(&mut pending, &mut Vec::new(), &mut Vec::new(), true)?;
        return match page::try_attach_island(pending) {
            Ok(res) => res.map(|()| None),
            Err(_) => Err("failed to attach inline island to active web event loop".into()),
        };
    }
    Ok(Some((app, Some(reg_key))))
}

/// Validates `pending` and any nested `extra_windows` synchronously (resolving `canvas_id`
/// lookups, checking `is_connected()`, and rejecting duplicates within the tree or — when
/// `check_active_host` is true — against the live non-quitting page host).
pub(super) fn validate_pending_tree(
    pending: &mut PendingIsland,
    seen_keys: &mut Vec<String>,
    seen_canvases: &mut Vec<web_sys::HtmlCanvasElement>,
    check_active_host: bool,
) -> Result<(), String> {
    let resolved = match pending.canvas.as_ref() {
        Some(c) => {
            if let Err(err) = validate_direct(c) {
                pending.control.fail(err.clone());
                return Err(err);
            }
            c.clone()
        }
        None => match resolve_by_id(&pending.canvas_id) {
            Ok(c) => {
                pending.canvas = Some(c.clone());
                c
            }
            Err(err) => {
                pending.control.fail(err.clone());
                return Err(err);
            }
        },
    };
    let dup_local = seen_keys.iter().any(|k| k == &pending.registry_key)
        || seen_canvases.iter().any(|c| c == &resolved);
    let dup_host = check_active_host && page::has_canvas_conflict(&pending.registry_key, &resolved);
    if dup_local || dup_host {
        let err = already_mounted(&pending.canvas_id);
        pending.control.fail(err.clone());
        return Err(err);
    }
    seen_keys.push(pending.registry_key.clone());
    seen_canvases.push(resolved);
    for extra in &mut pending.extra_windows {
        validate_pending_tree(extra, seen_keys, seen_canvases, check_active_host)?;
    }
    Ok(())
}
