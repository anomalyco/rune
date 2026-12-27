//! JavaScript-facing web island API (`mount_rune_island`, `JsIslandHandle`, `IslandHost`,
//! `register_island`, `register_json_island`, and `register_value_island`).
//!
//! Lets an existing web page or React host mount, update, unmount, and receive DOM `CustomEvent`s
//! from Rust-authored Rune panels without writing per-island `wasm_bindgen` wrappers or pulling
//! `serde` into `rune`.

use std::cell::RefCell;
use std::rc::Rc;

use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};

use super::super::web_math::islands::js_bridge as math;
use crate::{App, AppHandle, AppSpec, Cx, El, IslandHandle, Tx};

#[wasm_bindgen(module = "/src/platform/web/islands/js_bridge.js")]
extern "C" {
    #[wasm_bindgen(catch, js_name = createOwnedCanvas)]
    fn create_owned_canvas_js(
        container: &web_sys::Element,
        name: &str,
    ) -> Result<web_sys::HtmlCanvasElement, JsValue>;

    #[wasm_bindgen(js_name = removeOwnedCanvas)]
    fn remove_owned_canvas_js(container: &web_sys::Element, canvas: &web_sys::HtmlCanvasElement);

    #[wasm_bindgen(catch, js_name = dispatchIslandEvent)]
    fn dispatch_island_event_js(
        element: &web_sys::Element,
        event_type: &str,
        detail_json: &str,
    ) -> Result<bool, JsValue>;
}

/// Lifecycle interface for a single mounted JavaScript-driven island returned by
/// [`register_island`].
pub trait JsMountedIsland {
    /// Applies a new JSON-encoded props payload pushed from JavaScript.
    fn update(&self, props_json: &str) -> Result<(), String>;

    /// Unmounts the island and releases its Rune runtime, observers, and DOM listeners.
    ///
    /// Must be safe to ignore or skip when already unmounted; [`JsIslandHandle::unmount`] invokes
    /// it at most once.
    fn unmount(&self);

    /// Whether the underlying island is currently mounted.
    fn is_mounted(&self) -> bool {
        true
    }
}

/// Host DOM context passed to a registered island factory when JavaScript calls
/// [`mount_rune_island`].
///
/// Cloneable so islands can store it inside their state `S` and emit bubbling, composed
/// `CustomEvent`s directly from UI handlers without thread-local globals.
#[derive(Clone, Debug)]
pub struct IslandHost {
    name: Rc<str>,
    element: web_sys::Element,
    canvas: web_sys::HtmlCanvasElement,
    owns_canvas: bool,
}

impl IslandHost {
    /// Registered name under which this island was mounted.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Host DOM element passed to [`mount_rune_island`] (either the caller's container
    /// `HTMLElement` or its `<canvas>`). Outgoing events from [`Self::emit`] dispatch on this
    /// element.
    pub fn element(&self) -> &web_sys::Element {
        &self.element
    }

    /// `<canvas>` backing this island (either passed directly or created by Rune inside a
    /// container `HTMLElement`).
    pub fn canvas(&self) -> &web_sys::HtmlCanvasElement {
        &self.canvas
    }

    /// Whether Rune created [`Self::canvas`] inside a container host element and will remove it on
    /// unmount.
    pub fn owns_canvas(&self) -> bool {
        self.owns_canvas
    }

    /// Mounts `app` onto this island's `<canvas>` with `preserve_host_focus(true)` so mounting an
    /// island does not steal keyboard focus from the host page.
    ///
    /// Call [`crate::web::mount_canvas`] directly with `host.canvas().clone()` if a custom factory
    /// explicitly needs `preserve_host_focus(false)`.
    pub fn mount<S: 'static>(&self, app: App<S>) -> Result<(AppHandle<S>, IslandHandle), String> {
        super::mount_canvas(self.canvas.clone(), app.preserve_host_focus(true))
    }

    /// Dispatches a bubbling, composed, cancelable DOM `CustomEvent` named `event_type` on
    /// [`Self::element`] with `detail` parsed from `detail_json` (blank input sends `null`).
    pub fn emit(&self, event_type: &str, detail_json: &str) -> Result<(), String> {
        let event_type = math::validate_event_type(event_type)?;
        let detail_json = math::normalize_event_detail_json(detail_json);
        dispatch_island_event_js(&self.element, event_type, detail_json)
            .map(|_| ())
            .map_err(|err| format_js_error("failed to dispatch island event", err))
    }

    /// Serializes `detail` with `rune-json` and dispatches it via [`Self::emit`].
    pub fn emit_value(&self, event_type: &str, detail: &rune_json::Value) -> Result<(), String> {
        let json = math::encode_event_value(detail)?;
        self.emit(event_type, &json)
    }
}

type IslandRegistry = math::JsIslandRegistry<IslandHost, Box<dyn JsMountedIsland>>;

thread_local! {
    static REGISTRY: RefCell<IslandRegistry> = RefCell::default();
}

/// Registers a named factory invoked whenever JavaScript calls [`mount_rune_island`].
///
/// Re-registering an existing `name` replaces the previous factory. Returns `Err` when `name` is
/// empty, whitespace-only, or contains a NUL byte.
pub fn register_island(
    name: impl Into<String>,
    mount_fn: impl Fn(IslandHost, &str) -> Result<Box<dyn JsMountedIsland>, String> + 'static,
) -> Result<(), String> {
    let displaced = REGISTRY.with(|reg| reg.borrow_mut().register(name.into(), Rc::new(mount_fn)))?;
    drop(displaced);
    Ok(())
}

/// Removes a previously registered island factory, returning `true` if one was present.
pub fn unregister_island(name: &str) -> bool {
    let removed = REGISTRY.with(|reg| reg.borrow_mut().unregister(name));
    let existed = removed.is_some();
    drop(removed);
    existed
}

struct JsonMountedIsland<S: 'static, P: Send + 'static> {
    app: AppHandle<S>,
    island: IslandHandle,
    parse_props: fn(&str) -> Result<P, String>,
    apply_props: fn(&mut S, P, &mut Tx),
}

impl<S: 'static, P: Send + 'static> JsMountedIsland for JsonMountedIsland<S, P> {
    fn update(&self, props_json: &str) -> Result<(), String> {
        if self.island.inner.is_closed() {
            return Err(math::UNMOUNTED_ERROR.into());
        }
        let props = (self.parse_props)(props_json)?;
        let apply = self.apply_props;
        self.app.update_island(&self.island, move |state, tx| {
            apply(state, props, tx);
        });
        Ok(())
    }

    fn unmount(&self) {
        self.island.unmount();
    }

    fn is_mounted(&self) -> bool {
        self.island.is_mounted()
    }
}

/// Registers a typed, JSON-driven Rune island without requiring `serde` in `rune`.
///
/// Callers supply `parse_props` using either Rune's built-in `rune_json` crate or their own JSON
/// decoder (for example `serde_json` in the application crate). Initial props are parsed
/// synchronously before mounting so invalid JSON rejects without starting the island or leaving an
/// owned `<canvas>` behind; subsequent [`JsIslandHandle::update`] calls parse synchronously and
/// queue `apply_props` onto the island via [`AppHandle::update_island`].
pub fn register_json_island<S, P>(
    name: impl Into<String>,
    parse_props: fn(&str) -> Result<P, String>,
    init: fn(IslandHost, P) -> S,
    apply_props: fn(&mut S, P, &mut Tx),
    view: fn(&S, &mut Cx<S>) -> El,
) -> Result<(), String>
where
    S: 'static,
    P: Send + 'static,
{
    register_island(name, move |host, props_json| {
        let props = parse_props(props_json)?;
        let title = host.name().to_owned();
        let state = init(host.clone(), props);
        let app =
            AppSpec::without_init(title, math::DEFAULT_ISLAND_SIZE, view).with_state(state);
        let (app_handle, island_handle) = host.mount(app)?;
        Ok(Box::new(JsonMountedIsland {
            app: app_handle,
            island: island_handle,
            parse_props,
            apply_props,
        }))
    })
}

/// Convenience wrapper around [`register_json_island`] that decodes incoming JSON into
/// [`rune_json::Value`].
pub fn register_value_island<S>(
    name: impl Into<String>,
    init: fn(IslandHost, rune_json::Value) -> S,
    apply_props: fn(&mut S, rune_json::Value, &mut Tx),
    view: fn(&S, &mut Cx<S>) -> El,
) -> Result<(), String>
where
    S: 'static,
{
    register_json_island(name, math::parse_props_value, init, apply_props, view)
}

struct OwnedCanvas(Option<(web_sys::Element, web_sys::HtmlCanvasElement)>);

impl Drop for OwnedCanvas {
    fn drop(&mut self) {
        if let Some((container, canvas)) = self.0.take() {
            remove_owned_canvas_js(&container, &canvas);
        }
    }
}

/// JavaScript-facing handle returned by [`mount_rune_island`].
///
/// Supports multiple independent islands on one page and idempotent [`Self::unmount`] (safe under
/// React `<StrictMode>` mount → unmount → remount cycles). Dropping the handle also unmounts the
/// island and removes any Rune-owned child `<canvas>`.
#[wasm_bindgen]
pub struct JsIslandHandle {
    name: String,
    canvas: web_sys::HtmlCanvasElement,
    slot: RefCell<math::ActiveIslandSlot<dyn JsMountedIsland, OwnedCanvas>>,
}

impl JsIslandHandle {
    fn mounted_ref(&self) -> Option<Rc<dyn JsMountedIsland>> {
        self.slot.try_borrow().ok().and_then(|slot| slot.mounted())
    }
}

#[wasm_bindgen]
impl JsIslandHandle {
    /// Registered name of this island.
    pub fn name(&self) -> String {
        self.name.clone()
    }

    /// Whether the underlying island is currently mounted and has not been unmounted.
    pub fn is_mounted(&self) -> bool {
        self.mounted_ref()
            .is_some_and(|mounted| mounted.is_mounted())
    }

    /// Delivers a JSON-encoded props update to the island.
    ///
    /// Returns an error if the handle has already been unmounted or if parsing `props_json` fails.
    pub fn update(&self, props_json: &str) -> Result<(), JsValue> {
        let Some(mounted) = self.mounted_ref() else {
            return Err(JsValue::from_str(math::UNMOUNTED_ERROR));
        };
        mounted
            .update(props_json)
            .map_err(|err| JsValue::from_str(&err))
    }

    /// Unmounts the island, detaching its observers, listeners, and runtime, and removing any
    /// `<canvas>` Rune created inside a container host element. Safe to call more than once.
    pub fn unmount(&self) {
        let taken = self
            .slot
            .try_borrow_mut()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some((mounted, owned)) = taken {
            mounted.unmount();
            super::super::platform::detach_native_views_for_canvas(self.canvas.as_ref());
            drop(owned);
        }
    }
}

impl Drop for JsIslandHandle {
    fn drop(&mut self) {
        if let Some((mounted, owned)) = self.slot.get_mut().take() {
            mounted.unmount();
            super::super::platform::detach_native_views_for_canvas(self.canvas.as_ref());
            drop(owned);
        }
    }
}

impl std::fmt::Debug for JsIslandHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsIslandHandle")
            .field("name", &self.name)
            .field("mounted", &self.is_mounted())
            .finish()
    }
}

/// Mounts the registered Rune island `name` into `element`.
///
/// `element` may be either an `HTMLCanvasElement` (mounted directly and preserved on unmount) or a
/// container `HTMLElement` (Rune creates a `100% × 100%` child `<canvas>` and removes it on
/// unmount). Passing a container element is recommended for React `<StrictMode>` so each remount
/// receives a fresh `<canvas>`. When `props_json` is omitted (`null`/`undefined`) or blank, `"{}"`
/// is passed to the island factory.
#[wasm_bindgen]
pub fn mount_rune_island(
    element: web_sys::Element,
    name: &str,
    props_json: Option<String>,
) -> Result<JsIslandHandle, JsValue> {
    let name = math::validate_island_name(name).map_err(|err| JsValue::from_str(&err))?;
    let factory = REGISTRY
        .with(|reg| reg.borrow().get(name))
        .ok_or_else(|| JsValue::from_str(&format!("no Rune island registered with name {name:?}")))?;
    if !element.is_connected() {
        return Err(JsValue::from_str(
            "rune island host element is not connected to the document",
        ));
    }
    let (canvas, owned) = if let Some(canvas) = element.dyn_ref::<web_sys::HtmlCanvasElement>() {
        (canvas.clone(), OwnedCanvas(None))
    } else if element.dyn_ref::<web_sys::HtmlElement>().is_some() {
        let canvas = create_owned_canvas_js(&element, name).map_err(|err| {
            JsValue::from_str(&format_js_error("failed to create island canvas", err))
        })?;
        (canvas.clone(), OwnedCanvas(Some((element.clone(), canvas))))
    } else {
        return Err(JsValue::from_str(
            "rune island host element must be an HTMLElement or HTMLCanvasElement",
        ));
    };
    let handle_canvas = canvas.clone();
    let host = IslandHost {
        name: Rc::from(name),
        element,
        canvas,
        owns_canvas: owned.0.is_some(),
    };
    let props = math::normalize_props_json(props_json.as_deref());
    let mounted = factory(host, props).map_err(|err| JsValue::from_str(&err))?;
    Ok(JsIslandHandle {
        name: name.to_owned(),
        canvas: handle_canvas,
        slot: RefCell::new(math::ActiveIslandSlot::new(Rc::from(mounted), owned)),
    })
}

#[cold]
#[inline(never)]
fn format_js_error(prefix: &str, err: JsValue) -> String {
    let msg = err
        .as_string()
        .or_else(|| {
            err.is_object()
                .then(|| js_sys::Reflect::get(&err, &JsValue::from_str("message")).ok())
                .flatten()
                .and_then(|v| v.as_string())
        })
        .unwrap_or_else(|| format!("{err:?}"));
    format!("{prefix}: {msg}")
}
