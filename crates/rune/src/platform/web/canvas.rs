//! Synchronous `<canvas>` lookup (including bounded incremental open-shadow-root traversal),
//! validation, and startup conflict checks for the `wasm32` browser shell.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use wasm_bindgen::JsCast;

use crate::app::web_island;
use crate::platform::target_hooks::ErasedWebApp;

use super::islands::PendingIsland;
use super::web_math::canvas::{
    self as math, CanvasLookupError, MAX_SHADOW_NODES, MAX_SHADOW_ROOTS, ResolvedCanvasKind,
};
use super::{islands, page};

static NEXT_CANVAS_KEY: AtomicU64 = AtomicU64::new(1);

/// Resolved primary canvas target returned to `PendingApp::from_erased`.
pub(super) type PreparedPrimary = (
    ErasedWebApp,
    Option<String>,
    Option<web_sys::HtmlCanvasElement>,
);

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

/// Looks up `id` in `doc` and (when absent from the light DOM) via bounded incremental traversal
/// across open shadow roots. Uses an explicit `Element` stack with `first_element_child` /
/// `next_element_sibling` so traversal stops immediately once the target is found or
/// `MAX_SHADOW_NODES` elements are visited, without allocating a full-DOM `NodeList`.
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
            if budget.truncated {
                return;
            }
            let first = match root {
                SearchRoot::Document(d) => d.document_element(),
                SearchRoot::Shadow(sr) => sr.first_element_child(),
            };
            let mut stack = Vec::new();
            if let Some(el) = first {
                stack.push(el);
            }
            while let Some(el) = stack.pop() {
                if !budget.visit_node() {
                    break;
                }
                if let Some(sr) = el.shadow_root() {
                    out.push_back(SearchRoot::Shadow(sr));
                }
                // Push sibling before first child to visit elements in document order.
                if let Some(next) = el.next_element_sibling() {
                    stack.push(next);
                }
                if let Some(child) = el.first_element_child() {
                    stack.push(child);
                }
            }
        },
    )
}

/// Best-effort lookup of `<canvas id="…">` for error reporting (checks open shadow roots too).
pub(super) fn find_canvas_best_effort(id: &str) -> Option<web_sys::HtmlCanvasElement> {
    let display = web_island::display_canvas_id(id);
    if math::validate_canvas_id(display).is_err() {
        return None;
    }
    let doc = web_sys::window().and_then(|w| w.document())?;
    let (el, _) = find_element_by_id(&doc, display);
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

/// Validates pre-queued shared-state `WebIsland` targets (ID strings or direct-canvas tokens)
/// synchronously, checking existence, `<canvas>` tag, connectedness, and duplicates.
pub(super) fn validate_shared_targets(
    raw_targets: &[String],
    seen_keys: &mut Vec<String>,
    seen_canvases: &mut Vec<web_sys::HtmlCanvasElement>,
    check_active_host: bool,
) -> Result<(), String> {
    for raw in raw_targets {
        let (display_id, key_opt, resolved) = if web_island::is_direct_canvas(raw) {
            let display = web_island::display_canvas_id(raw);
            let Some(canvas) = web_island::peek_direct_canvas(raw) else {
                return Err(CanvasLookupError::NotFound { truncated: false }.message(display));
            };
            validate_direct(&canvas)?;
            (display, None, canvas)
        } else {
            let canvas = resolve_by_id(raw)?;
            (raw.as_str(), Some(raw.as_str()), canvas)
        };
        let dup_local = key_opt.is_some_and(|key| seen_keys.iter().any(|k| k == key))
            || seen_canvases.iter().any(|c| c == &resolved);
        let dup_host = check_active_host && page::has_canvas_conflict(key_opt, &resolved);
        if dup_local || dup_host {
            return Err(already_mounted(display_id));
        }
        if let Some(key) = key_opt {
            seen_keys.push(key.to_owned());
        }
        seen_canvases.push(resolved);
    }
    Ok(())
}

/// Resolves and validates `app`'s primary canvas target synchronously. If `app` can attach as an
/// inline island on an already-running non-quitting page host, attaches it and returns `Ok(None)`;
/// otherwise returns `Ok(Some((app, primary_registry_key, primary_canvas)))` for `PendingApp`.
pub(super) fn prepare_or_attach_inline(
    mut app: ErasedWebApp,
) -> Result<Option<PreparedPrimary>, String> {
    let target = match app.canvas_id.take() {
        Some(raw) if web_island::is_direct_canvas(&raw) => {
            let display_id = web_island::display_canvas_id(&raw).to_owned();
            let canvas = match web_island::take_direct_canvas(&raw) {
                Some(c) => c,
                None => {
                    let err = CanvasLookupError::NotFound { truncated: false }.message(&display_id);
                    app.fail_pending_islands(&err);
                    return Err(err);
                }
            };
            if let Err(err) = validate_direct(&canvas) {
                app.fail_pending_islands(&err);
                return Err(err);
            }
            let reg_key = next_registry_key(&display_id, true);
            app.canvas_id = (!display_id.is_empty()).then_some(display_id.clone());
            Some((display_id, reg_key, canvas))
        }
        Some(id) => {
            let canvas = match resolve_by_id(&id) {
                Ok(c) => c,
                Err(err) => {
                    app.fail_pending_islands(&err);
                    return Err(err);
                }
            };
            app.canvas_id = Some(id.clone());
            Some((id.clone(), id, canvas))
        }
        None => None,
    };
    let Some((display_id, reg_key, canvas)) = target else {
        return Ok(Some((app, None, None)));
    };
    if app.web_inline && !app.document {
        let can_attach = match page::can_attach_inline(
            Some(&reg_key),
            &display_id,
            Some(&canvas),
            true,
            false,
        ) {
            Ok(can) => can,
            Err(err) => {
                app.fail_pending_islands(&err);
                return Err(err);
            }
        };
        if can_attach {
            let shared_targets = app.pending_shared_island_targets();
            let mut sk = vec![reg_key.clone()];
            let mut sc = vec![canvas.clone()];
            if let Err(err) = validate_shared_targets(&shared_targets, &mut sk, &mut sc, true) {
                app.fail_pending_islands(&err);
                return Err(err);
            }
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
            pending.canvas = Some(canvas);
            validate_pending_tree(&mut pending, &mut Vec::new(), &mut Vec::new(), true)?;
            return match page::try_attach_island(pending) {
                Ok(res) => res.map(|()| None),
                Err(_) => Err("failed to attach inline island to active web event loop".into()),
            };
        }
    }
    Ok(Some((app, Some(reg_key), Some(canvas))))
}

/// Validates `pending`, its queued shared-island targets, and any nested `extra_windows`
/// synchronously (resolving `canvas_id` lookups, checking `is_connected()`, and rejecting
/// duplicates within the tree or — when `check_active_host` is true — against the live page host).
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
    let dup_host =
        check_active_host && page::has_canvas_conflict(Some(&pending.registry_key), &resolved);
    if dup_local || dup_host {
        let err = already_mounted(&pending.canvas_id);
        pending.control.fail(err.clone());
        return Err(err);
    }
    seen_keys.push(pending.registry_key.clone());
    seen_canvases.push(resolved);
    if let Err(err) = validate_shared_targets(
        &pending.shared_targets,
        seen_keys,
        seen_canvases,
        check_active_host,
    ) {
        pending.control.fail(err.clone());
        return Err(err);
    }
    for extra in &mut pending.extra_windows {
        validate_pending_tree(extra, seen_keys, seen_canvases, check_active_host)?;
    }
    Ok(())
}
