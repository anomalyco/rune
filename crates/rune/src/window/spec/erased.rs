//! Type-erased window specs, dynamic `open_window`, and multi-window flattening/validation.

use super::WindowSpec;

thread_local! {
    /// Windows [`open_window`] asked for, which the event loop starts at the end of its turn.
    static OPENED: std::cell::RefCell<Vec<AnyWindowSpec>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Opens another window in the running app's event loop, with its own state, retained tree,
/// focus and clocks, as the windows a `run_windows` factory returns do: a second document
/// window, or a tab dragged out of its strip. Call it on the UI thread (a handler, an update,
/// `on_ready`); the window starts at the end of the turn. It keeps the app running as the
/// factory's windows do, so the app ends when the last of them closes. Its key must differ
/// from every open window's; a duplicate or empty key isn't opened and closes the returned
/// handle with [`WindowHandle::failure`](crate::WindowHandle::failure) set. If initial native
/// creation fails, its host finishes (freeing the key even with `keep_running`), closes the
/// handle with the reason, drops queued/later requests, and runs optional `on_open_failed` then
/// `on_close` once (never `on_ready`). The handle places, focuses and closes it, and its requests
/// wait for it to start. Headless runs host the window
/// too, keyed by its spec key, so `--window KEY` reaches it for `--snap`, `--tree` and
/// `--script` (and `--desktop` draws it on the virtual desktop).
#[inline]
pub fn open_window<S: 'static>(spec: WindowSpec<S>) -> crate::WindowHandle {
    let handle = crate::WindowHandle::new(&spec.key);
    push_opened(AnyWindowSpec(Box::new(Erased { spec, handle: Some(handle.clone()), secondary: false })));
    handle
}

#[inline(never)]
fn push_opened(opened: AnyWindowSpec) {
    OPENED.with(|o| o.borrow_mut().push(opened));
    #[cfg(target_os = "android")]
    crate::platform::android::notify_opened();
    #[cfg(target_arch = "wasm32")]
    crate::platform::web::notify_opened();
}

/// The windows `open_window` queued since the last call.
pub(crate) fn take_opened() -> Vec<AnyWindowSpec> {
    OPENED.with(|o| std::mem::take(&mut *o.borrow_mut()))
}

/// Whether `open_window` queued any window since the last `take_opened`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn has_opened() -> bool {
    OPENED.with(|o| !o.borrow().is_empty())
}

/// A `WindowSpec` of any state type, for factories that mix them:
/// `vec![review.boxed(), settings.into()]`.
pub struct AnyWindowSpec(Box<dyn ErasedWindow>);

impl AnyWindowSpec {
    pub fn key(&self) -> &str { self.0.key() }

    /// Rejects this unstarted window spec (for example due to an empty or duplicate key),
    /// permanently closing its returned [`WindowHandle`](crate::WindowHandle) with `reason` and
    /// closing any independent [`AppHandle`](crate::AppHandle) queues.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn reject(self, reason: String) { self.0.reject(reason); }

    /// Whether this window shares app state `S` with a primary window
    /// (`App::shared_window`, `Tx::open_shared_window`, or `AppHandle::open_shared_window`).
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
    pub(crate) fn is_shared(&self) -> bool { self.0.is_shared() }

    /// Whether this entry hosts a native overlay (`App::overlay` or `AppHandle::overlay`) in a
    /// headless run.
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
    pub(crate) fn is_overlay(&self) -> bool { self.0.is_overlay() }

    /// Whether this window (or any attached secondary window/overlay) creates or prewarms a
    /// native surface at launch rather than starting completely windowless.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    pub(crate) fn opens_at_launch(&self) -> bool { self.0.opens_at_launch() }

    /// Wraps a native [`OverlayHost`](crate::overlay::OverlayHost) for headless hosting.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
    pub(crate) fn overlay(host: crate::overlay::OverlayHost) -> Self {
        Self(Box::new(ErasedOverlay(host)))
    }

    /// A window `App::window` added: it closes by hiding and never keeps the loop running alone.
    pub(crate) fn secondary<T: 'static>(mut spec: WindowSpec<T>, handle: crate::WindowHandle) -> Self {
        spec.app.keep_running = true;
        Self(Box::new(Erased { spec, handle: Some(handle), secondary: true }))
    }

    /// A secondary window sharing `shared_state` with its primary window; never keeps the loop
    /// running alone.
    pub(crate) fn shared_secondary<S: 'static>(
        spec: super::SharedWindowSpec<S>,
        shared_state: std::rc::Rc<crate::runtime::SharedState<S>>,
        handle: crate::WindowHandle,
    ) -> Self {
        Self(Box::new(ErasedShared { spec, shared_state, handle }))
    }

    /// Extracts the typed `(SharedWindowSpec<S>, WindowHandle)` when this spec is a shared
    /// secondary window for state `S`, returning `Err(self)` otherwise.
    #[inline]
    pub(crate) fn into_shared_spec<S: 'static>(
        self,
    ) -> Result<(super::SharedWindowSpec<S>, crate::WindowHandle), Self> {
        match self.0.into_shared_any() {
            Ok(boxed) => match boxed.downcast::<(super::SharedWindowSpec<S>, crate::WindowHandle)>() {
                Ok(pair) => Ok(*pair),
                Err(_) => shared_spec_type_mismatch(),
            },
            Err(erased) => Err(Self(erased)),
        }
    }

    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    pub(crate) fn try_resolve_args(&mut self, inherited: crate::tooling::Args) -> Result<crate::tooling::Args, crate::tooling::StartError> {
        self.0.try_resolve_args(inherited)
    }

    /// Render this window headless; `scale` converts a physical size option to points.
    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    pub(crate) fn headless(self, args: crate::tooling::Args, scale: f32) -> Result<(), crate::tooling::StartError> { self.0.headless(args, scale) }

    /// Build this window as a hosted window inside a non-`--desktop` headless run.
    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    pub(crate) fn into_headless(
        self,
        args: &crate::tooling::Args,
        selected: bool,
        apply_scene: bool,
        scale: f32,
        dark: bool,
        wake: crate::tooling::HeadlessWake,
    ) -> Result<crate::tooling::HostedWindow, crate::tooling::StartError> {
        self.0.into_headless(args, selected, apply_scene, scale, dark, wake)
    }

    /// This window as one member of a `--desktop` composite; `selected` takes `--scene`.
    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    pub(crate) fn desktop(self, args: &crate::tooling::Args, selected: bool, scale: f32) -> Result<Box<dyn crate::desktop::Member>, crate::tooling::StartError> {
        self.0.desktop(args, selected, scale)
    }

    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    pub(crate) fn has_dev_state(&self) -> bool {
        self.0.has_dev_state()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    pub(crate) fn collect_service_messages(&self, out: &mut Vec<String>) {
        self.0.collect_service_messages(out);
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub(crate) fn start(self, inherited: crate::tooling::Args, cx: crate::window::Start<'_>) -> Option<Box<dyn crate::window::AnyHost>> {
        self.0.start(inherited, cx)
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn wants_mobile_prewarm(&self, env_cpu_first: Option<&str>) -> bool {
        self.0.wants_mobile_prewarm(env_cpu_first)
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn into_android_page(self) -> crate::platform::android::stack::PageEntry {
        self.0.into_android_page()
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn has_canvas_id(&self) -> bool {
        self.0.has_canvas_id()
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn into_web_island(self) -> Result<crate::platform::web::PendingIsland, String> {
        self.0.into_web_island()
    }

    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn into_web_in_canvas(self) -> Result<crate::platform::web_math::in_canvas::PendingInCanvasWindow, String> {
        self.0.into_web_in_canvas()
    }
}

impl<S: 'static> From<WindowSpec<S>> for AnyWindowSpec {
    fn from(spec: WindowSpec<S>) -> Self { Self(Box::new(Erased { spec, handle: None, secondary: false })) }
}

trait ErasedWindow {
    fn key(&self) -> &str;
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn reject(self: Box<Self>, reason: String);
    fn is_shared(&self) -> bool { false }
    fn is_overlay(&self) -> bool { false }
    fn into_shared_any(self: Box<Self>) -> Result<Box<dyn std::any::Any>, Box<dyn ErasedWindow>>;
    fn take_windows(&mut self) -> Vec<AnyWindowSpec>;
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
    fn take_overlays(&mut self) -> Vec<AnyWindowSpec> { Vec::new() }
    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
    fn try_resolve_args(&mut self, inherited: crate::tooling::Args) -> Result<crate::tooling::Args, crate::tooling::StartError>;
    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
    fn headless(self: Box<Self>, args: crate::tooling::Args, scale: f32) -> Result<(), crate::tooling::StartError>;
    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
    fn into_headless(
        self: Box<Self>,
        args: &crate::tooling::Args,
        selected: bool,
        apply_scene: bool,
        scale: f32,
        dark: bool,
        wake: crate::tooling::HeadlessWake,
    ) -> Result<crate::tooling::HostedWindow, crate::tooling::StartError>;
    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
    fn desktop(self: Box<Self>, args: &crate::tooling::Args, selected: bool, scale: f32) -> Result<Box<dyn crate::desktop::Member>, crate::tooling::StartError>;
    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    fn has_dev_state(&self) -> bool;
    #[cfg(not(target_arch = "wasm32"))]
    fn collect_service_messages(&self, _out: &mut Vec<String>) {}
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    fn opens_at_launch(&self) -> bool;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn start(self: Box<Self>, inherited: crate::tooling::Args, cx: crate::window::Start<'_>) -> Option<Box<dyn crate::window::AnyHost>>;
    #[cfg(any(target_os = "android", test))]
    fn wants_mobile_prewarm(&self, env_cpu_first: Option<&str>) -> bool;
    #[cfg(any(target_os = "android", test))]
    fn into_android_page(self: Box<Self>) -> crate::platform::android::stack::PageEntry;
    #[cfg(target_arch = "wasm32")]
    fn has_canvas_id(&self) -> bool { false }
    #[cfg(target_arch = "wasm32")]
    fn into_web_island(self: Box<Self>) -> Result<crate::platform::web::PendingIsland, String>;
    #[cfg(any(target_arch = "wasm32", test))]
    fn into_web_in_canvas(self: Box<Self>) -> Result<crate::platform::web_math::in_canvas::PendingInCanvasWindow, String>;
}

struct Erased<S: 'static> {
    spec: WindowSpec<S>,
    #[cfg_attr(all(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
    handle: Option<crate::WindowHandle>,
    #[cfg_attr(all(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
    secondary: bool,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline(never)]
fn reject_erased_core(handle: Option<&crate::WindowHandle>, core: &crate::app::SharedCore, reason: String) {
    if let Some(handle) = handle {
        handle.mark_closed(Some(reason.clone()));
    }
    core.set_window_error(Some(reason));
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
fn collect_child_service_messages(windows: &[AnyWindowSpec], out: &mut Vec<String>) {
    for win in windows {
        win.collect_service_messages(out);
    }
}

#[cfg(all(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
#[inline(never)]
fn take_overlays_core(
    overlays: Vec<Box<dyn crate::overlay::PendingOverlay>>,
    core: &crate::app::SharedCore,
    defaults: &mut dyn FnMut() -> crate::overlay::OverlayDefaults,
) -> Vec<AnyWindowSpec> {
    let mut out: Vec<AnyWindowSpec> = overlays
        .into_iter()
        .map(|ov| AnyWindowSpec::overlay(ov.into_overlay_host()))
        .collect();
    if core.has_overlays() {
        let defaults = defaults();
        for build in core.take_overlays() {
            if let Some(pending) = build(&defaults) {
                out.push(AnyWindowSpec::overlay(pending.into_overlay_host()));
            }
        }
    }
    out
}

#[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
#[cold]
#[inline(never)]
fn without_tooling_error() -> crate::tooling::StartError {
    crate::tooling::StartError::Window(crate::tooling::WITHOUT_TOOLING.into())
}

#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
#[cold]
#[inline(never)]
fn shared_standalone_headless_error(key: &str) -> crate::tooling::StartError {
    crate::tooling::StartError::Headless(format!(
        "shared window {key:?} must run alongside its primary window"
    ))
}

#[cfg(any(target_os = "android", test))]
#[inline(never)]
fn wants_mobile_prewarm_core(cpu_first: crate::CpuFirst, has_gpu: bool, env_cpu_first: Option<&str>) -> bool {
    cpu_first.resolve(env_cpu_first).mobile_auto_prewarm(has_gpu)
}

#[cold]
#[inline(never)]
fn shared_spec_type_mismatch() -> ! {
    unreachable!("App<S>::windows only holds SharedWindowSpec<S> for its own S")
}

#[cfg(target_arch = "wasm32")]
#[inline(never)]
fn prepare_web_island_control(
    canvas_id: Option<&str>,
) -> Result<(String, std::sync::Arc<crate::app::IslandControl>), String> {
    let Some(canvas_id) = canvas_id else {
        return Err("web extra windows without canvas_id must open in-canvas".into());
    };
    let canvas_id = canvas_id.to_owned();
    let control = crate::app::IslandControl::new(canvas_id.clone());
    Ok((canvas_id, control))
}

#[cfg(target_arch = "wasm32")]
#[cold]
#[inline(never)]
fn shared_web_island_error() -> String {
    "shared native windows are unsupported on web; use App::web_island or WebIsland".to_owned()
}

#[cfg(any(target_arch = "wasm32", test))]
#[cold]
#[inline(never)]
fn reject_shared_web_in_canvas(handle: &crate::WindowHandle) -> String {
    let reason = "shared native windows are unsupported on web; use App::web_island or WebIsland".to_owned();
    handle.mark_closed(Some(reason.clone()));
    reason
}

impl<S: 'static> ErasedWindow for Erased<S> {
    fn key(&self) -> &str { &self.spec.key }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn reject(self: Box<Self>, reason: String) {
        reject_erased_core(self.handle.as_ref(), &self.spec.app.shared.core, reason);
        self.spec.app.shared.close_host();
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn collect_service_messages(&self, out: &mut Vec<String>) {
        self.spec.app.on_services.collect_messages(out);
        collect_child_service_messages(&self.spec.app.windows, out);
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn opens_at_launch(&self) -> bool { self.spec.app.opens_at_launch() }
    fn into_shared_any(self: Box<Self>) -> Result<Box<dyn std::any::Any>, Box<dyn ErasedWindow>> { Err(self) }
    fn take_windows(&mut self) -> Vec<AnyWindowSpec> { std::mem::take(&mut self.spec.app.windows) }
    // Kept empty without `tooling` so `Erased<S>`'s vtable never instantiates `ErasedOverlay` or
    // pulls headless/desktop overlay hosting into a release binary.
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn take_overlays(&mut self) -> Vec<AnyWindowSpec> { Vec::new() }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn take_overlays(&mut self) -> Vec<AnyWindowSpec> {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            let overlays = std::mem::take(&mut self.spec.app.overlays);
            let app = &self.spec.app;
            take_overlays_core(overlays, &app.shared.core, &mut || {
                crate::overlay::headless::overlay_defaults_from_app(app)
            })
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        Vec::new()
    }
    fn try_resolve_args(&mut self, inherited: crate::tooling::Args) -> Result<crate::tooling::Args, crate::tooling::StartError> {
        self.spec.app.try_resolve_args(inherited)
    }
    // A trait object's methods are all linked with it: without the `tooling` feature these
    // bodies (never called then: `run` refuses a headless run first) keep headless rendering
    // out of a release app.
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn headless(self: Box<Self>, _: crate::tooling::Args, _: f32) -> Result<(), crate::tooling::StartError> {
        Err(without_tooling_error())
    }
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn into_headless(self: Box<Self>, _: &crate::tooling::Args, _: bool, _: bool, _: f32, _: bool, _: crate::tooling::HeadlessWake) -> Result<crate::tooling::HostedWindow, crate::tooling::StartError> {
        Err(without_tooling_error())
    }
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn desktop(self: Box<Self>, _: &crate::tooling::Args, _: bool, _: f32) -> Result<Box<dyn crate::desktop::Member>, crate::tooling::StartError> {
        Err(without_tooling_error())
    }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn headless(self: Box<Self>, args: crate::tooling::Args, scale: f32) -> Result<(), crate::tooling::StartError> {
        crate::tooling::headless_window_spec_keyed(self.spec.key, self.spec.app, self.spec.options, self.handle, self.secondary, args, scale)
    }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn into_headless(
        self: Box<Self>,
        args: &crate::tooling::Args,
        selected: bool,
        apply_scene: bool,
        scale: f32,
        dark: bool,
        wake: crate::tooling::HeadlessWake,
    ) -> Result<crate::tooling::HostedWindow, crate::tooling::StartError> {
        let Erased { spec, handle, secondary } = *self;
        crate::tooling::HostedWindow::from_spec(spec, handle, secondary, args, selected, apply_scene, scale, dark, wake)
    }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn desktop(self: Box<Self>, args: &crate::tooling::Args, selected: bool, scale: f32) -> Result<Box<dyn crate::desktop::Member>, crate::tooling::StartError> {
        let Erased { spec, handle, secondary } = *self;
        Ok(Box::new(crate::desktop::Window::try_new(spec, handle, args, selected, !secondary, scale)?))
    }
    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    fn has_dev_state(&self) -> bool { self.spec.app.dev_state.is_some() }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn start(self: Box<Self>, inherited: crate::tooling::Args, cx: crate::window::Start<'_>) -> Option<Box<dyn crate::window::AnyHost>> {
        let inherited = secondary_args(self.secondary, &self.spec.key, inherited);
        crate::window::start(self.spec, self.handle, !self.secondary, inherited, cx)
    }
    #[cfg(any(target_os = "android", test))]
    fn wants_mobile_prewarm(&self, env_cpu_first: Option<&str>) -> bool {
        wants_mobile_prewarm_core(self.spec.app.cpu_first, self.spec.app.gpu.is_some(), env_cpu_first)
    }
    #[cfg(any(target_os = "android", test))]
    fn into_android_page(self: Box<Self>) -> crate::platform::android::stack::PageEntry {
        let Erased { spec, handle, secondary } = *self;
        crate::platform::android::stack::PageEntry::from_spec(spec, handle, secondary)
    }
    #[cfg(target_arch = "wasm32")]
    fn has_canvas_id(&self) -> bool { self.spec.app.canvas_id.is_some() }
    #[cfg(target_arch = "wasm32")]
    fn into_web_island(self: Box<Self>) -> Result<crate::platform::web::PendingIsland, String> {
        let Erased { mut spec, .. } = *self;
        let (canvas_id, control) = prepare_web_island_control(spec.app.canvas_id.as_deref())?;
        spec.app.window_options = spec.options;
        crate::platform::web::pending_island_from_app(canvas_id, spec.key, spec.app, control, false)
    }
    #[cfg(any(target_arch = "wasm32", test))]
    fn into_web_in_canvas(self: Box<Self>) -> Result<crate::platform::web_math::in_canvas::PendingInCanvasWindow, String> {
        let Erased { spec, handle, secondary } = *self;
        Ok(crate::platform::web_math::in_canvas::PendingInCanvasWindow::from_spec(spec, handle, secondary))
    }
}

struct ErasedShared<S: 'static> {
    spec: super::SharedWindowSpec<S>,
    #[cfg_attr(all(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
    shared_state: std::rc::Rc<crate::runtime::SharedState<S>>,
    #[cfg_attr(all(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
    handle: crate::WindowHandle,
}

impl<S: 'static> ErasedWindow for ErasedShared<S> {
    fn key(&self) -> &str { &self.spec.key }
    #[cfg(not(target_arch = "wasm32"))]
    fn opens_at_launch(&self) -> bool { self.spec.options.visible }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn reject(self: Box<Self>, reason: String) {
        self.handle.mark_closed(Some(reason));
    }
    fn is_shared(&self) -> bool { true }
    fn into_shared_any(self: Box<Self>) -> Result<Box<dyn std::any::Any>, Box<dyn ErasedWindow>> {
        let ErasedShared { spec, handle, .. } = *self;
        Ok(Box::new((spec, handle)))
    }
    fn take_windows(&mut self) -> Vec<AnyWindowSpec> { Vec::new() }
    fn try_resolve_args(&mut self, inherited: crate::tooling::Args) -> Result<crate::tooling::Args, crate::tooling::StartError> { Ok(inherited) }
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn headless(self: Box<Self>, _: crate::tooling::Args, _: f32) -> Result<(), crate::tooling::StartError> {
        Err(without_tooling_error())
    }
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn into_headless(self: Box<Self>, _: &crate::tooling::Args, _: bool, _: bool, _: f32, _: bool, _: crate::tooling::HeadlessWake) -> Result<crate::tooling::HostedWindow, crate::tooling::StartError> {
        Err(without_tooling_error())
    }
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn desktop(self: Box<Self>, _: &crate::tooling::Args, _: bool, _: f32) -> Result<Box<dyn crate::desktop::Member>, crate::tooling::StartError> {
        Err(without_tooling_error())
    }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn headless(self: Box<Self>, _args: crate::tooling::Args, _scale: f32) -> Result<(), crate::tooling::StartError> {
        Err(shared_standalone_headless_error(&self.spec.key))
    }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn into_headless(
        self: Box<Self>,
        args: &crate::tooling::Args,
        selected: bool,
        _apply_scene: bool,
        scale: f32,
        dark: bool,
        wake: crate::tooling::HeadlessWake,
    ) -> Result<crate::tooling::HostedWindow, crate::tooling::StartError> {
        let ErasedShared { spec, shared_state, handle } = *self;
        Ok(crate::tooling::HostedWindow::from_shared_spec(spec, shared_state, handle, args, selected, scale, dark, wake))
    }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn desktop(self: Box<Self>, args: &crate::tooling::Args, selected: bool, scale: f32) -> Result<Box<dyn crate::desktop::Member>, crate::tooling::StartError> {
        let ErasedShared { spec, shared_state, handle } = *self;
        Ok(Box::new(crate::desktop::Window::new_shared(spec, shared_state, handle, args, selected, scale)))
    }
    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    fn has_dev_state(&self) -> bool { false }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn start(self: Box<Self>, inherited: crate::tooling::Args, cx: crate::window::Start<'_>) -> Option<Box<dyn crate::window::AnyHost>> {
        let inherited = secondary_args(true, &self.spec.key, inherited);
        crate::window::start_shared(self.spec, self.shared_state, self.handle, inherited, cx)
    }
    #[cfg(any(target_os = "android", test))]
    fn wants_mobile_prewarm(&self, env_cpu_first: Option<&str>) -> bool {
        wants_mobile_prewarm_core(crate::CpuFirst::Auto, false, env_cpu_first)
    }
    #[cfg(any(target_os = "android", test))]
    fn into_android_page(self: Box<Self>) -> crate::platform::android::stack::PageEntry {
        let ErasedShared { spec, shared_state, handle } = *self;
        crate::platform::android::stack::PageEntry::from_shared_spec(spec, shared_state, handle)
    }
    #[cfg(target_arch = "wasm32")]
    fn into_web_island(self: Box<Self>) -> Result<crate::platform::web::PendingIsland, String> {
        Err(shared_web_island_error())
    }
    #[cfg(any(target_arch = "wasm32", test))]
    fn into_web_in_canvas(self: Box<Self>) -> Result<crate::platform::web_math::in_canvas::PendingInCanvasWindow, String> {
        Err(reject_shared_web_in_canvas(&self.handle))
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn secondary_args(secondary: bool, key: &str, mut inherited: crate::tooling::Args) -> crate::tooling::Args {
    // A secondary window is not what --scene, --size or --stage describe unless --window selects it.
    if secondary && inherited.window.as_deref() != Some(key) {
        inherited.scene = None;
        inherited.size = None;
        inherited.stage = None;
    }
    inherited
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
struct ErasedOverlay(crate::overlay::OverlayHost);

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
impl ErasedWindow for ErasedOverlay {
    fn key(&self) -> &str { self.0.name() }
    #[cfg(not(target_arch = "wasm32"))]
    fn opens_at_launch(&self) -> bool { crate::overlay::PendingOverlay::opens_at_launch(&self.0) }
    fn reject(self: Box<Self>, reason: String) { self.0.reject_headless(reason); }
    fn is_overlay(&self) -> bool { true }
    fn into_shared_any(self: Box<Self>) -> Result<Box<dyn std::any::Any>, Box<dyn ErasedWindow>> { Err(self) }
    fn take_windows(&mut self) -> Vec<AnyWindowSpec> { Vec::new() }
    fn try_resolve_args(&mut self, inherited: crate::tooling::Args) -> Result<crate::tooling::Args, crate::tooling::StartError> {
        Ok(inherited)
    }
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn headless(self: Box<Self>, _: crate::tooling::Args, _: f32) -> Result<(), crate::tooling::StartError> {
        Err(without_tooling_error())
    }
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn into_headless(self: Box<Self>, _: &crate::tooling::Args, _: bool, _: bool, _: f32, _: bool, _: crate::tooling::HeadlessWake) -> Result<crate::tooling::HostedWindow, crate::tooling::StartError> {
        Err(without_tooling_error())
    }
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn desktop(self: Box<Self>, _: &crate::tooling::Args, _: bool, _: f32) -> Result<Box<dyn crate::desktop::Member>, crate::tooling::StartError> {
        Err(without_tooling_error())
    }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn headless(self: Box<Self>, args: crate::tooling::Args, scale: f32) -> Result<(), crate::tooling::StartError> {
        crate::tooling::headless_overlay_standalone(self.0, args, scale)
    }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn into_headless(
        self: Box<Self>,
        args: &crate::tooling::Args,
        selected: bool,
        apply_scene: bool,
        scale: f32,
        dark: bool,
        wake: crate::tooling::HeadlessWake,
    ) -> Result<crate::tooling::HostedWindow, crate::tooling::StartError> {
        crate::tooling::HostedWindow::from_overlay(self.0, args, selected, apply_scene, scale, dark, wake)
    }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn desktop(self: Box<Self>, args: &crate::tooling::Args, selected: bool, scale: f32) -> Result<Box<dyn crate::desktop::Member>, crate::tooling::StartError> {
        Ok(Box::new(crate::desktop::DesktopOverlay::try_new(self.0, args, selected, scale)?))
    }
    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    fn has_dev_state(&self) -> bool { false }
    fn start(self: Box<Self>, _inherited: crate::tooling::Args, _cx: crate::window::Start<'_>) -> Option<Box<dyn crate::window::AnyHost>> {
        None
    }
    #[cfg(any(target_os = "android", test))]
    fn wants_mobile_prewarm(&self, _env_cpu_first: Option<&str>) -> bool { false }
    #[cfg(any(target_os = "android", test))]
    fn into_android_page(self: Box<Self>) -> crate::platform::android::stack::PageEntry {
        unreachable!("overlays are never turned into Android stack pages")
    }
    #[cfg(any(target_arch = "wasm32", test))]
    fn into_web_in_canvas(self: Box<Self>) -> Result<crate::platform::web_math::in_canvas::PendingInCanvasWindow, String> {
        let reason = "overlays are never turned into in-canvas windows".to_owned();
        self.0.reject_headless(reason.clone());
        Err(reason)
    }
}

/// Each window followed by those its app added with `App::window`, depth first.
#[inline]
pub(crate) fn flatten(windows: impl IntoIterator<Item = AnyWindowSpec>) -> Vec<AnyWindowSpec> {
    flatten_iter(&mut windows.into_iter())
}

#[inline(never)]
fn flatten_iter(windows: &mut dyn Iterator<Item = AnyWindowSpec>) -> Vec<AnyWindowSpec> {
    let mut out = Vec::new();
    for mut window in windows {
        let children = window.0.take_windows();
        out.push(window);
        out.extend(flatten_iter(&mut children.into_iter()));
    }
    out
}

/// Like [`flatten`], then appends every window's registered and queued overlays after all windows
/// (for headless `--list-windows`, `--window`, scripting, and `--desktop`).
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
#[inline]
pub(crate) fn flatten_with_overlays(windows: impl IntoIterator<Item = AnyWindowSpec>) -> Vec<AnyWindowSpec> {
    flatten_with_overlays_iter(&mut windows.into_iter())
}

#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
#[inline(never)]
fn flatten_with_overlays_iter(windows: &mut dyn Iterator<Item = AnyWindowSpec>) -> Vec<AnyWindowSpec> {
    let mut out = flatten_iter(windows);
    let mut overlays = Vec::new();
    for window in &mut out {
        overlays.extend(window.0.take_overlays());
    }
    out.extend(overlays);
    out
}

pub(crate) fn validate(windows: &[AnyWindowSpec]) -> Result<(), String> {
    // Window keys are app-defined identifiers, not untrusted input, so FxHash is safe here.
    let mut keys = rune_core::fx::FxHashSet::with_capacity_and_hasher(windows.len(), Default::default());
    for window in windows {
        if window.key().is_empty() || !keys.insert(window.key()) { return Err(format!("empty or duplicate window key: {:?}", window.key())); }
    }
    Ok(())
}
