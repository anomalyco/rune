//! Browser `navigator.gpu` discovery, async adapter/device negotiation, error scopes,
//! `uncapturederror` listener, `device.lost` promise watcher, and monotonic device identity.

use core::cell::{Cell, RefCell};
use core::fmt;
use core::future::{Future, Ready, ready};
use core::num::NonZeroU64;
use std::rc::Rc;
use std::sync::Arc;

use js_sys::{Array, Object, Promise};
use rune_core::web_promise::{JsFuture, spawn_local};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::*;

use crate::error_hub::{ErrorHub, ErrorScopeGuard as HubErrorScopeGuard};
use crate::types::{
    AdapterInfo, AllocatorReport, Backend, Backends, CreateSurfaceError, DeviceDescriptor,
    DeviceKey, DeviceLostReason, DeviceType, Error, ErrorFilter, Features,
    InstanceDescriptor, InternalCounters, Label, Limits, MAXIMUM_SUBGROUP_MAX_SIZE,
    MINIMUM_SUBGROUP_MIN_SIZE, PollError, PollStatus, PollType, PresentationTimestamp,
    RequestAdapterError, RequestAdapterOptions, RequestDeviceError, SurfaceTarget, TextureFormat,
    TextureFormatFeatures, WgslLanguageFeatures,
};

use super::bindings::{
    Gpu, GpuAdapter, GpuAdapterInfo, GpuDevice, GpuDeviceLostInfo, GpuUncapturedErrorEvent,
    get_prop, get_string, get_u32, get_u64, js_error_message, js_obj, set_bool, set_cached_str,
    set_f64, set_label, set_prop, set_u32,
};
use super::cache::{Atom, error_filter_atom, with_atom, with_cached_str};
use super::resources::{QueueInner, WebGpuQueue};
use super::staged_write::is_webkit_user_agent;
use super::surface::WebGpuSurface;
use super::{
    classify_adapter_device_type, features_from_webgpu_names, features_to_webgpu_names,
    is_device_lost_scope_rejection, next_device_identity, power_preference_to_webgpu,
    validate_webgpu_device_request,
};

/// Callback trait matching `wgpu::UncapturedErrorHandler` for browser `uncapturederror` events.
pub trait UncapturedErrorHandler: Fn(Error) + Send + Sync + 'static {}
impl<F: Fn(Error) + Send + Sync + 'static> UncapturedErrorHandler for F {}

#[derive(Debug)]
struct JsErrorMessage(String);

impl fmt::Display for JsErrorMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl core::error::Error for JsErrorMessage {}

/// Classifies a browser `GPUError`, `GPUPipelineError`, or JS rejection into a typed [`Error`].
pub(crate) fn classify_gpu_error(err: &JsValue) -> Error {
    let name = get_string(err, Atom::Name)
        .or_else(|| get_prop(err, Atom::Constructor).and_then(|ctor| get_string(&ctor, Atom::Name)))
        .unwrap_or_default();
    let description = get_string(err, Atom::Message).unwrap_or_else(|| js_error_message(err));
    let source = Box::new(JsErrorMessage(description.clone()));
    if name == "GPUPipelineError" && get_string(err, Atom::Reason).as_deref() == Some("internal") {
        return Error::Internal { source, description };
    }
    match name.as_str() {
        "GPUOutOfMemoryError" => Error::OutOfMemory { source },
        "GPUInternalError" => Error::Internal { source, description },
        _ => Error::Validation { source, description },
    }
}

/// Discovers `navigator` in either a browser `Window` or a `WorkerGlobalScope`.
fn discover_navigator() -> Option<JsValue> {
    if let Some(window) = web_sys::window()
        && let Some(nav) = get_prop(window.as_ref(), Atom::Navigator)
    {
        return Some(nav);
    }
    let global = js_sys::global();
    get_prop(global.as_ref(), Atom::Navigator)
}

/// Discovers `navigator.gpu` in either a browser `Window` or a `WorkerGlobalScope`.
fn discover_navigator_gpu() -> Option<Gpu> {
    let nav = discover_navigator()?;
    Some(get_prop(&nav, Atom::Gpu)?.unchecked_into())
}

/// Builds a [`WebGpuQueue`], enabling staged `copyBufferToTexture` uploads on WebKit only.
fn make_queue(raw_device: &GpuDevice, max_buffer_size: u64) -> WebGpuQueue {
    let is_webkit = discover_navigator()
        .and_then(|nav| get_string(&nav, Atom::UserAgent))
        .is_some_and(|ua| is_webkit_user_agent(&ua));
    let staging_device = is_webkit.then(|| raw_device.clone());
    WebGpuQueue::new(QueueInner::new(raw_device.queue(), staging_device, max_buffer_size))
}

/// Direct WebGPU instance wrapping the browser's `navigator.gpu` entrypoint.
#[derive(Clone, Debug)]
pub struct WebGpuInstance {
    id: crate::types::DeviceKey,
    gpu: Option<Gpu>,
}
impl PartialEq for WebGpuInstance {
    fn eq(&self, other: &Self) -> bool { self.id == other.id }
}
impl Eq for WebGpuInstance {}

impl Default for WebGpuInstance {
    fn default() -> Self {
        Self::new(InstanceDescriptor::new_without_display_handle())
    }
}

impl WebGpuInstance {
    /// Creates an instance probing `navigator.gpu` on the active `Window` or `WorkerGlobalScope`,
    /// matching `wgpu::Instance::new(InstanceDescriptor)` by value.
    #[must_use]
    pub fn new(_desc: InstanceDescriptor) -> Self {
        Self { id: crate::types::DeviceKey::next(), gpu: discover_navigator_gpu() }
    }

    #[must_use]
    pub const fn enabled_backend_features() -> Backends {
        Backends::BROWSER_WEBGPU
    }

    #[must_use]
    pub fn raw_gpu(&self) -> Option<&Gpu> {
        self.gpu.as_ref()
    }

    /// Requests a browser WebGPU adapter asynchronously **without** touching any `<canvas>`, so a
    /// failed WebGPU probe never locks the canvas context against WebGL2 or 2D fallback.
    pub fn request_adapter(
        &self,
        options: &RequestAdapterOptions<&WebGpuSurface<'_>>,
    ) -> impl Future<Output = Result<WebGpuAdapter, RequestAdapterError>> + 'static {
        let gpu = self.gpu.clone();
        let power_preference = options.power_preference;
        let force_fallback = options.force_fallback_adapter;

        async move {
            let Some(gpu) = gpu else {
                return Err(not_found_error(Backends::empty(), Backends::BROWSER_WEBGPU));
            };
            let js_opts = js_obj();
            if let Some(pref) = power_preference_to_webgpu(power_preference) {
                set_cached_str(&js_opts, Atom::PowerPreference, pref);
            }
            if force_fallback {
                set_bool(&js_opts, Atom::ForceFallbackAdapter, true);
            }
            let value = JsFuture::from(gpu.request_adapter_with_options(&js_opts))
                .await
                .map_err(|_| not_found_error(Backends::BROWSER_WEBGPU, Backends::BROWSER_WEBGPU))?;
            if value.is_null() || value.is_undefined() {
                return Err(not_found_error(Backends::BROWSER_WEBGPU, Backends::BROWSER_WEBGPU));
            }
            let raw: GpuAdapter = value.unchecked_into();
            Ok(WebGpuAdapter {
                features: read_feature_set(&raw.features()),
                limits: read_supported_limits(&raw.limits()),
                info: read_adapter_info(&raw),
                raw,
            })
        }
    }

    /// Creates a `GPUCanvasContext` surface over an `HtmlCanvasElement` or `OffscreenCanvas`.
    pub fn create_surface<'window>(
        &self,
        target: impl Into<SurfaceTarget<'window>>,
    ) -> Result<WebGpuSurface<'window>, CreateSurfaceError> {
        let Some(gpu) = self.gpu.clone() else {
            return Err(CreateSurfaceError::from_message(
                "WebGPU is unavailable: navigator.gpu is missing",
            ));
        };
        WebGpuSurface::from_target(gpu, target.into())
    }

    #[must_use]
    pub fn wgsl_language_features(&self) -> WgslLanguageFeatures {
        let Some(gpu) = self.gpu.as_ref() else {
            return WgslLanguageFeatures::empty();
        };
        let raw = gpu.wgsl_language_features();
        let mut flags = WgslLanguageFeatures::empty();
        if let Ok(Some(iter)) = js_sys::try_iter(&raw) {
            for item in iter.flatten() {
                if let Some(name) = item.as_string() {
                    match name.as_str() {
                        "readonly_and_readwrite_storage_textures" => {
                            flags |= WgslLanguageFeatures::ReadOnlyAndReadWriteStorageTextures;
                        }
                        "packed_4x8_integer_dot_product" => {
                            flags |= WgslLanguageFeatures::Packed4x8IntegerDotProduct;
                        }
                        "unrestricted_pointer_parameters" => {
                            flags |= WgslLanguageFeatures::UnrestrictedPointerParameters;
                        }
                        "pointer_composite_access" => {
                            flags |= WgslLanguageFeatures::PointerCompositeAccess;
                        }
                        _ => {}
                    }
                }
            }
        }
        flags
    }

    /// Returns an empty adapter list: browser WebGPU only exposes async `requestAdapter`.
    pub fn enumerate_adapters(&self, _backends: Backends) -> Ready<Vec<WebGpuAdapter>> {
        ready(Vec::new())
    }

    #[must_use]
    pub fn poll_all(&self, _force_wait: bool) -> bool {
        true
    }
}

fn not_found_error(active: Backends, no_adapter: Backends) -> RequestAdapterError {
    RequestAdapterError::NotFound {
        active_backends: active,
        requested_backends: Backends::BROWSER_WEBGPU,
        supported_backends: Backends::BROWSER_WEBGPU,
        no_fallback_backends: Backends::empty(),
        no_adapter_backends: no_adapter,
        incompatible_surface_backends: Backends::empty(),
    }
}

/// Concrete browser WebGPU adapter.
#[derive(Clone, Debug)]
pub struct WebGpuAdapter {
    raw: GpuAdapter,
    features: Features,
    limits: Limits,
    info: AdapterInfo,
}

impl WebGpuAdapter {
    #[must_use] pub fn features(&self) -> Features { self.features }
    #[must_use] pub fn limits(&self) -> Limits { self.limits.clone() }
    #[must_use] pub fn get_info(&self) -> AdapterInfo { self.info.clone() }
    #[must_use] pub fn get_texture_format_features(&self, format: TextureFormat) -> TextureFormatFeatures {
        format.guaranteed_format_features(self.features)
    }
    #[must_use] pub fn get_presentation_timestamp(&self) -> PresentationTimestamp {
        PresentationTimestamp::INVALID_TIMESTAMP
    }
    #[must_use] pub fn is_surface_supported(&self, _surface: &WebGpuSurface<'_>) -> bool { true }
    #[must_use] pub const fn drm_node_ids(&self) -> Option<crate::types::DrmNodeIds> { None }
    #[inline] #[must_use] pub fn as_js_value(&self) -> &JsValue { self.raw.as_ref() }

    /// Wraps an already-acquired browser `GPUAdapter` JS object without calling `requestAdapter`
    /// (for example across an in-page `wasm32` dev-module swap). Returns `None` if `value` is not
    /// an object.
    #[must_use]
    pub fn from_js_value(value: JsValue) -> Option<Self> {
        if !value.is_object() {
            return None;
        }
        let raw: GpuAdapter = value.unchecked_into();
        Some(Self {
            features: read_feature_set(&raw.features()),
            limits: read_supported_limits(&raw.limits()),
            info: read_adapter_info(&raw),
            raw,
        })
    }

    /// Requests a logical [`WebGpuDevice`] and [`WebGpuQueue`], rejecting unsupported required
    /// features or limits cleanly instead of silently downgrading required capabilities.
    pub fn request_device(
        &self,
        desc: &DeviceDescriptor<Label<'_>>,
    ) -> impl Future<Output = Result<(WebGpuDevice, WebGpuQueue), RequestDeviceError>> + 'static
    {
        let raw_adapter = self.raw.clone();
        let adapter_info = self.info.clone();
        let label = desc.label.map(str::to_owned);
        let validated = validate_webgpu_device_request(
            desc.required_features,
            self.features,
            &desc.required_limits,
            &self.limits,
        );
        let requested_limits = desc.required_limits.clone();

        async move {
            let requested_features = validated.map_err(RequestDeviceError::from_message)?;

            let js_desc = js_obj();
            set_label(&js_desc, label.as_deref());
            let feature_names = features_to_webgpu_names(requested_features);
            if !feature_names.is_empty() {
                let arr = Array::new();
                for name in feature_names {
                    with_cached_str(name, |v| { arr.push(v); });
                }
                set_prop(&js_desc, Atom::RequiredFeatures, arr.as_ref());
            }
            let limits_obj = build_required_limits(&requested_limits);
            if Object::keys(&limits_obj).length() > 0 {
                set_prop(&js_desc, Atom::RequiredLimits, limits_obj.as_ref());
            }

            let dev_val = JsFuture::from(raw_adapter.request_device_with_descriptor(&js_desc))
                .await
                .map_err(|err| {
                    RequestDeviceError::from_message(format!(
                        "WebGPU requestDevice failed: {}",
                        js_error_message(&err)
                    ))
                })?;

            let raw_device: GpuDevice = dev_val.unchecked_into();
            let granted_features = read_feature_set(&raw_device.features());
            let granted_limits = read_supported_limits(&raw_device.limits());
            let queue = make_queue(&raw_device, granted_limits.max_buffer_size);
            let device = WebGpuDevice::new(
                raw_device,
                queue.clone(),
                granted_features,
                granted_limits,
                adapter_info,
                true,
            );
            Ok((device, queue))
        }
    }
}

type LostCallback = Box<dyn FnOnce(DeviceLostReason, String) + 'static>;

pub(crate) struct DeviceInner {
    pub(crate) identity: NonZeroU64,
    pub(crate) raw: GpuDevice,
    pub(crate) queue: WebGpuQueue,
    pub(crate) features: Features,
    pub(crate) limits: Limits,
    pub(crate) info: AdapterInfo,
    owns_raw: bool,
    pub(crate) lost: Cell<bool>,
    pub(crate) error_gen: Cell<u64>,
    pub(crate) error_hub: Arc<ErrorHub>,
    uncaptured_handler: RefCell<Option<Arc<dyn UncapturedErrorHandler>>>,
    lost_callback: RefCell<Option<LostCallback>>,
    lost_detail: RefCell<Option<(DeviceLostReason, String)>>,
    uncaptured_listener: RefCell<Option<Closure<dyn FnMut(GpuUncapturedErrorEvent)>>>,
}

impl Drop for DeviceInner {
    fn drop(&mut self) {
        // Take the listener out of RefCell before calling into JS removeEventListener.
        let listener = self.uncaptured_listener.borrow_mut().take();
        if let Some(listener) = listener {
            let target: &web_sys::EventTarget = self.raw.as_ref();
            let _ignore = target.remove_event_listener_with_callback(
                "uncapturederror",
                listener.as_ref().unchecked_ref(),
            );
        }
    }
}

/// Concrete browser WebGPU logical device (zero-vtable, single-threaded `Rc` handle).
#[derive(Clone)]
pub struct WebGpuDevice {
    pub(crate) inner: Rc<DeviceInner>,
    mipmap_cache: Rc<crate::mipmap::DeviceMipmapCache>,
}

impl fmt::Debug for WebGpuDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebGpuDevice")
            .field("identity", &self.inner.identity)
            .field("lost", &self.inner.lost.get())
            .field("error_gen", &self.inner.error_gen.get())
            .finish()
    }
}

impl PartialEq for WebGpuDevice {
    fn eq(&self, other: &Self) -> bool { self.inner.identity == other.inner.identity }
}
impl Eq for WebGpuDevice {}

impl core::hash::Hash for WebGpuDevice {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) { self.inner.identity.hash(state); }
}

impl WebGpuDevice {
    fn new(
        raw: GpuDevice,
        queue: WebGpuQueue,
        features: Features,
        limits: Limits,
        info: AdapterInfo,
        owns_raw: bool,
    ) -> Self {
        let inner = Rc::new(DeviceInner {
            identity: next_device_identity(),
            raw: raw.clone(),
            queue,
            features,
            limits,
            info,
            owns_raw,
            lost: Cell::new(false),
            error_gen: Cell::new(0),
            error_hub: ErrorHub::new(),
            uncaptured_handler: RefCell::new(None),
            lost_callback: RefCell::new(None),
            lost_detail: RefCell::new(None),
            uncaptured_listener: RefCell::new(None),
        });

        let weak_err = Rc::downgrade(&inner);
        let listener = Closure::<dyn FnMut(GpuUncapturedErrorEvent)>::new(
            move |event: GpuUncapturedErrorEvent| {
                let Some(dev) = weak_err.upgrade() else { return };
                dev.error_gen.set(dev.error_gen.get().wrapping_add(1));
                let err = classify_gpu_error(&event.error());
                let handler = dev.uncaptured_handler.borrow().clone();
                if let Some(handler) = handler {
                    handler(err);
                }
            },
        );
        let target: &web_sys::EventTarget = raw.as_ref();
        let _attached = target.add_event_listener_with_callback(
            "uncapturederror",
            listener.as_ref().unchecked_ref(),
        );
        *inner.uncaptured_listener.borrow_mut() = Some(listener);

        let weak_lost = Rc::downgrade(&inner);
        let lost_promise: Promise = raw.lost();
        spawn_local(async move {
            let outcome = JsFuture::from(lost_promise).await;
            let Some(dev) = weak_lost.upgrade() else { return };
            dev.lost.set(true);
            let (reason, message) = match outcome {
                Ok(val) if !val.is_null() && !val.is_undefined() => {
                    let info: GpuDeviceLostInfo = val.unchecked_into();
                    let reason = if info.reason() == "destroyed" {
                        DeviceLostReason::Destroyed
                    } else {
                        DeviceLostReason::Unknown
                    };
                    (reason, info.message())
                }
                Ok(_) => (DeviceLostReason::Unknown, String::new()),
                Err(err) => (DeviceLostReason::Unknown, js_error_message(&err)),
            };
            let cb = dev.lost_callback.borrow_mut().take();
            if let Some(cb) = cb {
                cb(reason, message);
            } else {
                *dev.lost_detail.borrow_mut() = Some((reason, message));
            }
        });

        Self { inner, mipmap_cache: Rc::default() }
    }

    #[inline] #[must_use] pub fn identity(&self) -> NonZeroU64 { self.inner.identity }
    #[inline] #[must_use] pub fn key(&self) -> DeviceKey { DeviceKey(self.inner.identity) }
    #[inline] pub(crate) fn mipmap_cache(&self) -> &crate::mipmap::DeviceMipmapCache { &self.mipmap_cache }
    #[inline] #[must_use] pub fn is_lost(&self) -> bool { self.inner.lost.get() }
    #[inline] #[must_use] pub fn error_gen(&self) -> u64 { self.inner.error_gen.get().wrapping_add(self.inner.error_hub.error_gen()) }
    #[inline] #[must_use] pub fn as_js_value(&self) -> &JsValue { self.inner.raw.as_ref() }
    #[inline] pub(crate) fn raw(&self) -> &GpuDevice { &self.inner.raw }
    #[inline] #[must_use] pub fn as_webgpu(&self) -> Option<&GpuDevice> { Some(&self.inner.raw) }
    #[must_use] pub fn features(&self) -> Features { self.inner.features }
    #[must_use] pub fn limits(&self) -> Limits { self.inner.limits.clone() }
    #[must_use] pub fn adapter_info(&self) -> AdapterInfo { self.inner.info.clone() }

    pub fn on_uncaptured_error(&self, handler: Arc<dyn UncapturedErrorHandler>) {
        let forward = Arc::clone(&handler);
        self.inner.error_hub.on_uncaptured_error(Arc::new(move |err| forward(err)));
        *self.inner.uncaptured_handler.borrow_mut() = Some(handler);
    }

    pub fn set_device_lost_callback(
        &self,
        callback: impl FnOnce(DeviceLostReason, String) + 'static,
    ) {
        // Release `lost_detail` RefMut before invoking `callback` so re-entrant registration works.
        let already_lost = self.inner.lost_detail.borrow_mut().take();
        if let Some((reason, message)) = already_lost {
            callback(reason, message);
            return;
        }
        *self.inner.lost_callback.borrow_mut() = Some(Box::new(callback));
    }

    pub fn push_error_scope(&self, filter: ErrorFilter) -> ErrorScopeGuard {
        let hub_guard = self.inner.error_hub.push_error_scope(filter);
        with_atom(error_filter_atom(filter), |f| self.inner.raw.push_error_scope(f));
        ErrorScopeGuard { device: self.inner.raw.clone(), hub_guard: Some(hub_guard), popped: false }
    }

    pub fn poll(&self, _poll_type: PollType) -> Result<PollStatus, PollError> {
        if self.inner.queue.in_flight_submissions() == 0 {
            Ok(PollStatus::QueueEmpty)
        } else {
            Ok(PollStatus::Poll)
        }
    }

    /// Wraps an already-acquired browser `GPUDevice` JS object and its `GPUQueue` without calling
    /// `requestDevice` (for example across an in-page `wasm32` dev-module swap). Attaches a fresh
    /// `uncapturederror` listener and `device.lost` watcher. Returns `None` if `value` is not an
    /// object.
    #[must_use]
    pub fn from_js_value(value: JsValue, adapter_info: AdapterInfo) -> Option<(Self, WebGpuQueue)> {
        if !value.is_object() {
            return None;
        }
        let raw_device: GpuDevice = value.unchecked_into();
        let granted_features = read_feature_set(&raw_device.features());
        let granted_limits = read_supported_limits(&raw_device.limits());
        let queue = make_queue(&raw_device, granted_limits.max_buffer_size);
        let device = Self::new(
            raw_device,
            queue.clone(),
            granted_features,
            granted_limits,
            adapter_info,
            true,
        );
        Some((device, queue))
    }

    /// Adopts an externally owned browser `GPUDevice` and verifies that `queue` is that device's
    /// `GPUQueue` (`device.queue === queue`).
    ///
    /// Unlike [`Self::from_js_value`], calling [`Self::destroy`] on the returned handle releases
    /// Rune's caches without calling `GPUDevice.destroy()`, leaving device teardown with the
    /// external owner. Returns `None` if either value is not a JS object or `queue` does not
    /// belong to `device`.
    #[must_use]
    pub fn from_js_value_with_queue(
        device: JsValue,
        queue: &JsValue,
        adapter_info: AdapterInfo,
    ) -> Option<(Self, WebGpuQueue)> {
        if !device.is_object() || !queue.is_object() {
            return None;
        }
        let raw_device: GpuDevice = device.unchecked_into();
        let dev_queue = raw_device.queue();
        if AsRef::<JsValue>::as_ref(&dev_queue) != queue {
            return None;
        }
        let granted_features = read_feature_set(&raw_device.features());
        let granted_limits = read_supported_limits(&raw_device.limits());
        let wrapped_queue = make_queue(&raw_device, granted_limits.max_buffer_size);
        let wrapped_device = Self::new(
            raw_device,
            wrapped_queue.clone(),
            granted_features,
            granted_limits,
            adapter_info,
            false,
        );
        Some((wrapped_device, wrapped_queue))
    }

    /// Releases this handle's retained scratch pools and mipmap cache without destroying the
    /// underlying browser `GPUDevice`, preparing it to be handed off to a replacement Wasm module.
    pub fn release_caches(&self) {
        self.inner.queue.clear_retained_scratch_pool();
        self.mipmap_cache.destroy();
    }

    pub fn destroy(&self) {
        self.inner.lost.set(true);
        self.release_caches();
        if self.inner.owns_raw {
            self.inner.raw.destroy();
        }
    }

    #[must_use] pub fn get_internal_counters(&self) -> InternalCounters { InternalCounters::default() }
    #[must_use] pub fn generate_allocator_report(&self) -> Option<AllocatorReport> { None }
}

/// Borrows the raw browser `GPUDevice` handle as `&JsValue`.
#[inline]
#[must_use]
pub fn raw_js_device(device: &WebGpuDevice) -> &JsValue {
    device.as_js_value()
}

/// RAII guard for a WebGPU `pushErrorScope` / `popErrorScope` pair.
#[must_use = "ErrorScopeGuard should be explicitly popped via `.pop()` to observe captured errors"]
pub struct ErrorScopeGuard {
    device: GpuDevice,
    hub_guard: Option<HubErrorScopeGuard>,
    popped: bool,
}

impl ErrorScopeGuard {
    pub fn pop(mut self) -> impl Future<Output = Option<Error>> + 'static {
        self.popped = true;
        let local = self.hub_guard.take().and_then(|g| g.pop().into_inner());
        let promise = self.device.pop_error_scope();
        async move {
            let browser = match JsFuture::from(promise).await {
                Ok(val) if val.is_null() || val.is_undefined() => None,
                Ok(val) => Some(classify_gpu_error(&val)),
                Err(err) => {
                    let name = get_string(&err, Atom::Name);
                    if is_device_lost_scope_rejection(name.as_deref()) {
                        None
                    } else {
                        Some(classify_gpu_error(&err))
                    }
                }
            };
            local.or(browser)
        }
    }
}

impl Drop for ErrorScopeGuard {
    fn drop(&mut self) {
        if !self.popped {
            let promise = self.device.pop_error_scope();
            spawn_local(async move {
                let _settled = JsFuture::from(promise).await;
            });
        }
    }
}

fn read_feature_set(set: &js_sys::Set) -> Features {
    let mut names = Vec::new();
    if let Ok(Some(iter)) = js_sys::try_iter(set.as_ref()) {
        for item in iter.flatten() {
            if let Some(s) = item.as_string() {
                names.push(s);
            }
        }
    }
    features_from_webgpu_names(names.iter().map(String::as_str))
}

fn read_adapter_info(adapter: &GpuAdapter) -> AdapterInfo {
    let mut info = AdapterInfo::new(DeviceType::Other, Backend::BrowserWebGpu);
    let raw_info = adapter.info();
    let mut fallback_flag = None;
    if !raw_info.is_null() && !raw_info.is_undefined() {
        let gpu_info: GpuAdapterInfo = raw_info.unchecked_into();
        fallback_flag = gpu_info.is_fallback_adapter().as_bool();
        let (vendor, arch, device, desc) =
            (gpu_info.vendor(), gpu_info.architecture(), gpu_info.device(), gpu_info.description());
        info.name = if !desc.is_empty() {
            desc
        } else if !device.is_empty() {
            device
        } else if !arch.is_empty() {
            format!("{vendor} ({arch})")
        } else {
            vendor.clone()
        };
        info.driver = vendor;
        info.driver_info = arch;
        info.subgroup_min_size =
            get_u32(gpu_info.as_ref(), Atom::SubgroupMinSize).unwrap_or(MINIMUM_SUBGROUP_MIN_SIZE);
        info.subgroup_max_size =
            get_u32(gpu_info.as_ref(), Atom::SubgroupMaxSize).unwrap_or(MAXIMUM_SUBGROUP_MAX_SIZE);
    }
    // Fall back to legacy `GPUAdapter.isFallbackAdapter` only if `GPUAdapterInfo` omitted it.
    let is_fallback = fallback_flag
        .or_else(|| get_prop(adapter.as_ref(), Atom::IsFallbackAdapter).and_then(|v| v.as_bool()))
        .unwrap_or(false);
    info.device_type = classify_adapter_device_type(is_fallback);
    info
}

macro_rules! for_each_webgpu_limit {
    ($m:ident) => {
        $m!(max_u32, max_texture_dimension_1d, MaxTextureDimension1D);
        $m!(max_u32, max_texture_dimension_2d, MaxTextureDimension2D);
        $m!(max_u32, max_texture_dimension_3d, MaxTextureDimension3D);
        $m!(max_u32, max_texture_array_layers, MaxTextureArrayLayers);
        $m!(max_u32, max_bind_groups, MaxBindGroups);
        $m!(max_u32, max_bind_groups_plus_vertex_buffers, MaxBindGroupsPlusVertexBuffers);
        $m!(max_u32, max_bindings_per_bind_group, MaxBindingsPerBindGroup);
        $m!(max_u32, max_dynamic_uniform_buffers_per_pipeline_layout, MaxDynamicUniformBuffersPerPipelineLayout);
        $m!(max_u32, max_dynamic_storage_buffers_per_pipeline_layout, MaxDynamicStorageBuffersPerPipelineLayout);
        $m!(max_u32, max_sampled_textures_per_shader_stage, MaxSampledTexturesPerShaderStage);
        $m!(max_u32, max_samplers_per_shader_stage, MaxSamplersPerShaderStage);
        $m!(max_u32, max_storage_buffers_per_shader_stage, MaxStorageBuffersPerShaderStage);
        $m!(max_u32, max_storage_textures_per_shader_stage, MaxStorageTexturesPerShaderStage);
        $m!(max_u32, max_uniform_buffers_per_shader_stage, MaxUniformBuffersPerShaderStage);
        $m!(max_u64, max_uniform_buffer_binding_size, MaxUniformBufferBindingSize);
        $m!(max_u64, max_storage_buffer_binding_size, MaxStorageBufferBindingSize);
        $m!(min_u32, min_uniform_buffer_offset_alignment, MinUniformBufferOffsetAlignment);
        $m!(min_u32, min_storage_buffer_offset_alignment, MinStorageBufferOffsetAlignment);
        $m!(max_u32, max_vertex_buffers, MaxVertexBuffers);
        $m!(max_u64, max_buffer_size, MaxBufferSize);
        $m!(max_u32, max_vertex_attributes, MaxVertexAttributes);
        $m!(max_u32, max_vertex_buffer_array_stride, MaxVertexBufferArrayStride);
        $m!(max_u32, max_inter_stage_shader_variables, MaxInterStageShaderVariables);
        $m!(max_u32, max_color_attachments, MaxColorAttachments);
        $m!(max_u32, max_color_attachment_bytes_per_sample, MaxColorAttachmentBytesPerSample);
        $m!(max_u32, max_compute_workgroup_storage_size, MaxComputeWorkgroupStorageSize);
        $m!(max_u32, max_compute_invocations_per_workgroup, MaxComputeInvocationsPerWorkgroup);
        $m!(max_u32, max_compute_workgroup_size_x, MaxComputeWorkgroupSizeX);
        $m!(max_u32, max_compute_workgroup_size_y, MaxComputeWorkgroupSizeY);
        $m!(max_u32, max_compute_workgroup_size_z, MaxComputeWorkgroupSizeZ);
        $m!(max_u32, max_compute_workgroups_per_dimension, MaxComputeWorkgroupsPerDimension);
    };
}

fn read_supported_limits(raw: &Object) -> Limits {
    let v: &JsValue = raw.as_ref();
    let mut l = Limits::downlevel_webgl2_defaults();
    macro_rules! read_one {
        (max_u64, $field:ident, $atom:ident) => { if let Some(x) = get_u64(v, Atom::$atom) { l.$field = x; } };
        ($kind:ident, $field:ident, $atom:ident) => { if let Some(x) = get_u32(v, Atom::$atom) { l.$field = x; } };
    }
    for_each_webgpu_limit!(read_one);
    l
}

fn build_required_limits(req: &Limits) -> Object {
    let base = Limits::default();
    let obj = js_obj();
    macro_rules! write_one {
        (max_u32, $field:ident, $atom:ident) => { if req.$field > base.$field { set_u32(&obj, Atom::$atom, req.$field); } };
        (max_u64, $field:ident, $atom:ident) => { if req.$field > base.$field { set_f64(&obj, Atom::$atom, req.$field as f64); } };
        (min_u32, $field:ident, $atom:ident) => { if req.$field < base.$field && req.$field > 0 { set_u32(&obj, Atom::$atom, req.$field); } };
    }
    for_each_webgpu_limit!(write_one);
    obj
}