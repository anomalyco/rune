//! Type-erased window specs, dynamic `open_window`, and multi-window flattening/validation.

use super::WindowSpec;

mod walk;

#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
#[doc(hidden)] pub use walk::flatten;
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(unused_imports))]
#[doc(hidden)] pub use walk::flatten_with_overlays;

rune_core::tls::thread_local! {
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
    #[cfg(not(target_arch = "wasm32"))] handle.set_update_owner(spec.app.shared.core.id());
    push_opened(AnyWindowSpec::new_erased(Box::new(Erased { spec, handle: Some(handle.clone()), secondary: false })));
    handle
}

#[inline(never)]
fn push_opened(opened: AnyWindowSpec) {
    OPENED.with(|o| o.borrow_mut().push(opened));
    #[cfg(target_os = "android")]
    crate::platform::target_hooks::android_notify_opened();
    #[cfg(target_arch = "wasm32")]
    crate::platform::target_hooks::web_notify_opened();
}

/// The windows `open_window` queued since the last call.
#[doc(hidden)] pub fn take_opened() -> Vec<AnyWindowSpec> {
    OPENED.with(|o| std::mem::take(&mut *o.borrow_mut()))
}

/// Whether `open_window` queued any window since the last `take_opened`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn has_opened() -> bool {
    OPENED.with(|o| !o.borrow().is_empty())
}

/// A `WindowSpec` of any state type, for factories that mix them:
/// `vec![review.boxed(), settings.into()]`.
pub struct AnyWindowSpec(Option<Box<dyn ErasedWindow>>);

const _: () = assert!(
    std::mem::size_of::<AnyWindowSpec>() == std::mem::size_of::<Box<dyn ErasedWindow>>()
);

impl AnyWindowSpec {
    #[inline]
    fn new_erased(window: Box<dyn ErasedWindow>) -> Self { Self(Some(window)) }

    #[inline]
    fn inner(&self) -> &dyn ErasedWindow {
        self.0.as_deref().expect("AnyWindowSpec already consumed")
    }

    #[inline]
    fn inner_mut(&mut self) -> &mut dyn ErasedWindow {
        self.0.as_deref_mut().expect("AnyWindowSpec already consumed")
    }

    #[inline]
    fn into_inner(mut self) -> Box<dyn ErasedWindow> {
        self.0.take().expect("AnyWindowSpec already consumed")
    }

    pub fn key(&self) -> &str { self.inner().key() }

    /// Rejects this unstarted window spec (for example due to an empty or duplicate key),
    /// permanently closing its returned [`WindowHandle`](crate::WindowHandle) with `reason` and
    /// closing any independent [`AppHandle`](crate::AppHandle) queues.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn reject(self, reason: String) { self.into_inner().reject(reason); }

    /// Whether this window shares app state `S` with a primary window
    /// (`App::shared_window`, `Tx::open_shared_window`, or `AppHandle::open_shared_window`).
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
    #[doc(hidden)] pub fn is_shared(&self) -> bool { self.inner().is_shared() }

    /// Whether this entry hosts a native overlay (`App::overlay` or `AppHandle::overlay`) in a
    /// headless run.
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
    #[doc(hidden)] pub fn is_overlay(&self) -> bool { self.inner().is_overlay() }

    /// Whether this window (or any attached secondary window/overlay) creates or prewarms a
    /// native surface at launch rather than starting completely windowless.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    #[doc(hidden)] pub fn opens_at_launch(&self) -> bool { walk::opens_at_launch_iter(self) }

    /// Wraps a native [`OverlayHost`](crate::overlay::OverlayHost) for headless hosting.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
    #[doc(hidden)] pub fn overlay(host: crate::overlay::OverlayHost) -> Self {
        Self::new_erased(Box::new(ErasedOverlay(host)))
    }

    /// A window `App::window` added: it closes by hiding and never keeps the loop running alone.
    #[doc(hidden)] pub fn secondary<T: 'static>(mut spec: WindowSpec<T>, handle: crate::WindowHandle) -> Self {
        spec.app.keep_running = true;
        Self::new_erased(Box::new(Erased { spec, handle: Some(handle), secondary: true }))
    }

    /// A secondary window sharing `shared_state` with its primary window; never keeps the loop
    /// running alone.
    #[doc(hidden)] pub fn shared_secondary<S: 'static>(
        spec: super::SharedWindowSpec<S>,
        shared_state: std::rc::Rc<crate::runtime::SharedState<S>>,
        handle: crate::WindowHandle,
    ) -> Self {
        Self::new_erased(Box::new(ErasedShared { spec, shared_state, handle }))
    }

    /// Extracts the typed `(SharedWindowSpec<S>, WindowHandle)` when this spec is a shared
    /// secondary window for state `S`, returning `Err(self)` otherwise.
    #[inline]
    #[doc(hidden)] pub fn into_shared_spec<S: 'static>(
        self,
    ) -> Result<(super::SharedWindowSpec<S>, crate::WindowHandle), Self> {
        match self.into_inner().into_shared_any() {
            Ok(boxed) => match boxed.downcast::<(super::SharedWindowSpec<S>, crate::WindowHandle)>() {
                Ok(pair) => Ok(*pair),
                Err(_) => shared_spec_type_mismatch(),
            },
            Err(erased) => Err(Self::new_erased(erased)),
        }
    }

    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn try_resolve_args(&mut self, inherited: crate::app::Args) -> Result<crate::app::Args, crate::app::StartError> {
        self.inner_mut().try_resolve_args(inherited)
    }

    /// Unpacks this spec into a non-generic descriptor so headless and virtual-desktop
    /// hosting construct windows without `erased.rs` naming tooling or desktop modules.
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))]
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn into_headless_spec(self) -> crate::window::tooling_hooks::ErasedHeadlessSpec {
        self.into_inner().into_headless_spec()
    }

    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    #[doc(hidden)] pub fn has_dev_state(&self) -> bool {
        self.inner().has_dev_state()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    #[doc(hidden)] pub fn collect_service_messages(&self, out: &mut Vec<String>) {
        walk::collect_service_messages_iter(self, out);
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn start(self, inherited: crate::app::Args, cx: crate::window::Start<'_>) -> Option<Box<dyn crate::window::AnyHost>> {
        self.into_inner().start(inherited, cx)
    }

    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn wants_mobile_prewarm(&self, env_cpu_first: Option<&str>) -> bool {
        self.inner().wants_mobile_prewarm(env_cpu_first)
    }
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))] #[doc(hidden)] pub fn compositor_features(&self) -> rune_gpu::Features { self.inner().compositor_features() }
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn android_render_policy(&self) -> crate::platform::target_hooks::AndroidRenderPolicy {
        self.inner().android_render_policy()
    }

    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn into_android_page(self, subscribe: &mut dyn FnMut(crate::platform::target_hooks::MobileIncomingSinks)) -> crate::platform::target_hooks::ErasedAndroidPage {
        self.into_inner().into_android_page(subscribe)
    }

    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub fn has_canvas_id(&self) -> bool {
        self.inner().has_canvas_id()
    }

    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub fn into_web_island(self) -> Result<crate::platform::target_hooks::ErasedWebIsland, String> {
        self.into_inner().into_web_island()
    }

    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn into_web_in_canvas(self) -> Result<crate::platform::target_hooks::PendingInCanvasWindow, String> {
        self.into_inner().into_web_in_canvas()
    }
}

impl<S: 'static> From<WindowSpec<S>> for AnyWindowSpec {
    fn from(spec: WindowSpec<S>) -> Self {
        Self::new_erased(Box::new(Erased { spec, handle: None, secondary: false }))
    }
}

trait ErasedWindow {
    fn key(&self) -> &str;
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn reject(self: Box<Self>, reason: String);
    fn is_shared(&self) -> bool { false }
    fn is_overlay(&self) -> bool { false }
    fn into_shared_any(self: Box<Self>) -> Result<Box<dyn std::any::Any>, Box<dyn ErasedWindow>>;
    fn take_windows(&mut self) -> Vec<AnyWindowSpec>;
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    fn child_windows(&self) -> &[AnyWindowSpec] { &[] }
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
    fn take_overlays(&mut self) -> Vec<AnyWindowSpec> { Vec::new() }
    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
    fn try_resolve_args(&mut self, inherited: crate::app::Args) -> Result<crate::app::Args, crate::app::StartError>;
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))]
    fn into_headless_spec(self: Box<Self>) -> crate::window::tooling_hooks::ErasedHeadlessSpec;
    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    fn has_dev_state(&self) -> bool;
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    fn collect_own_service_messages(&self, _out: &mut Vec<String>) {}
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    fn opens_at_launch_self(&self) -> bool;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn start(self: Box<Self>, inherited: crate::app::Args, cx: crate::window::Start<'_>) -> Option<Box<dyn crate::window::AnyHost>>;
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    fn wants_mobile_prewarm(&self, env_cpu_first: Option<&str>) -> bool;
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))] fn compositor_features(&self) -> rune_gpu::Features { rune_gpu::Features::empty() }
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    fn android_render_policy(&self) -> crate::platform::target_hooks::AndroidRenderPolicy { Default::default() }
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    fn into_android_page(self: Box<Self>, subscribe: &mut dyn FnMut(crate::platform::target_hooks::MobileIncomingSinks)) -> crate::platform::target_hooks::ErasedAndroidPage;
    #[cfg(target_arch = "wasm32")]
    fn has_canvas_id(&self) -> bool { false }
    #[cfg(target_arch = "wasm32")]
    fn into_web_island(self: Box<Self>) -> Result<crate::platform::target_hooks::ErasedWebIsland, String>;
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    fn into_web_in_canvas(self: Box<Self>) -> Result<crate::platform::target_hooks::PendingInCanvasWindow, String>;
}

struct Erased<S: 'static> {
    spec: WindowSpec<S>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios"), allow(dead_code))]
    handle: Option<crate::WindowHandle>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios"), allow(dead_code))]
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

#[cfg(all(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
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


#[cfg(any(target_os = "android", test, feature = "test-hooks"))]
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

#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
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
    fn child_windows(&self) -> &[AnyWindowSpec] { &self.spec.app.windows }
    #[cfg(not(target_arch = "wasm32"))]
    fn collect_own_service_messages(&self, out: &mut Vec<String>) {
        self.spec.app.on_services.collect_messages(out);
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn opens_at_launch_self(&self) -> bool { self.spec.app.opens_at_launch_self() }
    fn into_shared_any(self: Box<Self>) -> Result<Box<dyn std::any::Any>, Box<dyn ErasedWindow>> { Err(self) }
    fn take_windows(&mut self) -> Vec<AnyWindowSpec> { std::mem::take(&mut self.spec.app.windows) }
    // Kept empty without `tooling` so `Erased<S>`'s vtable never instantiates `ErasedOverlay` or
    // pulls headless/desktop overlay hosting into a release binary.
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
    fn take_overlays(&mut self) -> Vec<AnyWindowSpec> { Vec::new() }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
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
    fn try_resolve_args(&mut self, inherited: crate::app::Args) -> Result<crate::app::Args, crate::app::StartError> {
        self.spec.app.try_resolve_args(inherited)
    }
    // A trait object's methods are all linked with it: omitting this slot outside
    // tooling/devtools-debug builds keeps headless lowering out of release apps.
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))]
    fn into_headless_spec(self: Box<Self>) -> crate::window::tooling_hooks::ErasedHeadlessSpec {
        crate::window::tooling_hooks::ErasedHeadlessSpec::Window(self)
    }
    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    fn has_dev_state(&self) -> bool { self.spec.app.dev_state.is_some() }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn start(self: Box<Self>, inherited: crate::app::Args, cx: crate::window::Start<'_>) -> Option<Box<dyn crate::window::AnyHost>> {
        let inherited = secondary_args(self.secondary, &self.spec.key, inherited);
        crate::window::start(self.spec, self.handle, !self.secondary, inherited, cx)
    }
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    fn wants_mobile_prewarm(&self, env_cpu_first: Option<&str>) -> bool {
        wants_mobile_prewarm_core(self.spec.app.cpu_first, self.spec.app.gpu.is_some(), env_cpu_first)
    }
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))] fn compositor_features(&self) -> rune_gpu::Features { self.spec.app.compositor.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features()) }
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    fn android_render_policy(&self) -> crate::platform::target_hooks::AndroidRenderPolicy {
        crate::platform::target_hooks::AndroidRenderPolicy::from_app(&self.spec.app)
    }
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    fn into_android_page(self: Box<Self>, subscribe: &mut dyn FnMut(crate::platform::target_hooks::MobileIncomingSinks)) -> crate::platform::target_hooks::ErasedAndroidPage {
        let Erased { spec, handle, secondary } = *self;
        crate::platform::target_hooks::ErasedAndroidPage::from_spec(spec, handle, secondary, subscribe)
    }
    #[cfg(target_arch = "wasm32")]
    fn has_canvas_id(&self) -> bool { self.spec.app.canvas_id.is_some() }
    #[cfg(target_arch = "wasm32")]
    fn into_web_island(self: Box<Self>) -> Result<crate::platform::target_hooks::ErasedWebIsland, String> {
        let Erased { mut spec, .. } = *self;
        let display = spec.app.canvas_id.as_deref().map(crate::app::web_island::display_canvas_id);
        let (canvas_id, control) = prepare_web_island_control(display)?;
        spec.app.window_options = spec.options;
        Ok((canvas_id, spec.key, crate::platform::target_hooks::ErasedWebApp::from_app(spec.app), control))
    }
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    fn into_web_in_canvas(self: Box<Self>) -> Result<crate::platform::target_hooks::PendingInCanvasWindow, String> {
        let Erased { spec, handle, secondary } = *self;
        Ok(crate::platform::target_hooks::PendingInCanvasWindow::from_spec(spec, handle, secondary))
    }
}

struct ErasedShared<S: 'static> {
    spec: super::SharedWindowSpec<S>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios"), allow(dead_code))]
    shared_state: std::rc::Rc<crate::runtime::SharedState<S>>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios"), allow(dead_code))]
    handle: crate::WindowHandle,
}

impl<S: 'static> ErasedWindow for ErasedShared<S> {
    fn key(&self) -> &str { &self.spec.key }
    #[cfg(not(target_arch = "wasm32"))]
    fn opens_at_launch_self(&self) -> bool { self.spec.options.visible }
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
    fn try_resolve_args(&mut self, inherited: crate::app::Args) -> Result<crate::app::Args, crate::app::StartError> { Ok(inherited) }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))]
    fn into_headless_spec(self: Box<Self>) -> crate::window::tooling_hooks::ErasedHeadlessSpec {
        crate::window::tooling_hooks::ErasedHeadlessSpec::Shared(self)
    }
    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    fn has_dev_state(&self) -> bool { false }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn start(self: Box<Self>, inherited: crate::app::Args, cx: crate::window::Start<'_>) -> Option<Box<dyn crate::window::AnyHost>> {
        let inherited = secondary_args(true, &self.spec.key, inherited);
        crate::window::start_shared(self.spec, self.shared_state, self.handle, inherited, cx)
    }
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    fn wants_mobile_prewarm(&self, env_cpu_first: Option<&str>) -> bool {
        wants_mobile_prewarm_core(crate::CpuFirst::Auto, false, env_cpu_first)
    }
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))] fn compositor_features(&self) -> rune_gpu::Features { self.spec.compositor.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features()) }
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    fn into_android_page(self: Box<Self>, _subscribe: &mut dyn FnMut(crate::platform::target_hooks::MobileIncomingSinks)) -> crate::platform::target_hooks::ErasedAndroidPage {
        let ErasedShared { spec, shared_state, handle } = *self;
        crate::platform::target_hooks::ErasedAndroidPage::from_shared_spec(spec, shared_state, handle)
    }
    #[cfg(target_arch = "wasm32")]
    fn into_web_island(self: Box<Self>) -> Result<crate::platform::target_hooks::ErasedWebIsland, String> {
        Err(shared_web_island_error())
    }
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    fn into_web_in_canvas(self: Box<Self>) -> Result<crate::platform::target_hooks::PendingInCanvasWindow, String> {
        Err(reject_shared_web_in_canvas(&self.handle))
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn secondary_args(secondary: bool, key: &str, mut inherited: crate::app::Args) -> crate::app::Args {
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
    fn opens_at_launch_self(&self) -> bool { crate::overlay::PendingOverlay::opens_at_launch(&self.0) }
    fn reject(self: Box<Self>, reason: String) { self.0.reject_headless(reason); }
    fn is_overlay(&self) -> bool { true }
    fn into_shared_any(self: Box<Self>) -> Result<Box<dyn std::any::Any>, Box<dyn ErasedWindow>> { Err(self) }
    fn take_windows(&mut self) -> Vec<AnyWindowSpec> { Vec::new() }
    fn try_resolve_args(&mut self, inherited: crate::app::Args) -> Result<crate::app::Args, crate::app::StartError> {
        Ok(inherited)
    }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))]
    fn into_headless_spec(self: Box<Self>) -> crate::window::tooling_hooks::ErasedHeadlessSpec {
        crate::window::tooling_hooks::ErasedHeadlessSpec::Overlay(self.0)
    }
    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    fn has_dev_state(&self) -> bool { false }
    fn start(self: Box<Self>, _inherited: crate::app::Args, _cx: crate::window::Start<'_>) -> Option<Box<dyn crate::window::AnyHost>> {
        None
    }
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    fn wants_mobile_prewarm(&self, _env_cpu_first: Option<&str>) -> bool { false }
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    fn into_android_page(self: Box<Self>, _subscribe: &mut dyn FnMut(crate::platform::target_hooks::MobileIncomingSinks)) -> crate::platform::target_hooks::ErasedAndroidPage {
        unreachable!("overlays are never turned into Android stack pages")
    }
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    fn into_web_in_canvas(self: Box<Self>) -> Result<crate::platform::target_hooks::PendingInCanvasWindow, String> {
        let reason = "overlays are never turned into in-canvas windows".to_owned();
        self.0.reject_headless(reason.clone());
        Err(reason)
    }
}

#[doc(hidden)] pub fn validate(windows: &[AnyWindowSpec]) -> Result<(), String> {
    // Window keys are app-defined identifiers, not untrusted input, so FxHash is safe here.
    let mut keys = rune_core::fx::FxHashSet::with_capacity_and_hasher(windows.len(), Default::default());
    for window in windows {
        if window.key().is_empty() || !keys.insert(window.key()) { return Err(format!("empty or duplicate window key: {:?}", window.key())); }
    }
    Ok(())
}

#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
mod hosted {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults, shared_runtime_for_spec};
    use crate::app::tooling_hooks::ErasedPlayground;
    use crate::app::{Args, QuitCleanupHook, QuitRequestHook, Shared, StartError, WindowRequests, runtime_for_configured};
    use crate::compose::Compositor;
    use crate::el::Tx;
    use crate::frame::compositor::{CompositorArgs, CpuCompositorArgs, CpuCompositorOutcome, render, render_cpu};
    use crate::runtime::{AppDriver, Env, RuntimeCore, Waker};
    use crate::window::tooling_hooks::{HostedBuildRequest, HostedBuiltWindow, HostedSharedSource, HostedWindowBackend, HostedWindowSource};
    use crate::app::shell_hooks::{MenuGuard, OnClipboardChange, OnOpenFiles, OnOpenUrl, OnPower, OnShare, PowerEvent, SharedContent, ShortcutsGuard};
    use crate::{AnyWindowSpec, CloseResponse, QuitCleanup, QuitReason, QuitResponse, ServiceInput, WindowHandle, WindowSpec};

    use super::{Erased, ErasedShared};

    struct TypedHostedApp<S: 'static> {
        rt: HostRuntime<S>,
        shared: Arc<Shared<S>>,
        shared_waker: Waker,
        shared_defaults: Option<SharedWindowDefaults>,
        comp: Option<Box<dyn Compositor<S>>>,
        on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
        on_quit_request: Option<QuitRequestHook<S>>,
        on_close: Option<fn(&mut S, &mut Tx)>,
        on_quit: Option<fn(&mut S, &mut Tx)>,
        on_quit_cleanup: Option<QuitCleanupHook<S>>,
        keep_visible_during_quit_cleanup: bool,
        on_reopen: Option<fn(&mut S, bool, &mut Tx) -> bool>,
        on_power: Option<OnPower<S>>,
        on_clipboard_change: Option<OnClipboardChange<S>>,
        on_open_url: Option<OnOpenUrl<S>>,
        on_open_files: Option<OnOpenFiles<S>>,
        on_share: Option<OnShare<S>>,
        on_services: crate::app::service::ServiceHandlers<S>,
        settle_ready: Option<(Duration, Box<dyn FnMut(&S) -> bool>)>,
    }

    impl<S: 'static> HostedWindowBackend for TypedHostedApp<S> {
        fn rt(&self) -> &RuntimeCore { self.rt.core() }
        fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.core_mut() }
        fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) { self.rt.with_driver(f); }
        fn run_reopen(&mut self, has_visible_windows: bool) -> bool {
            let Some(f) = self.on_reopen else { return false };
            let mut handled = false;
            self.rt.update(|s, tx| handled = f(s, has_visible_windows, tx));
            handled
        }
        fn run_power(&mut self, event: PowerEvent) {
            if let Some(f) = self.on_power { self.rt.update(|s, tx| f(s, event, tx)); }
        }
        fn run_clipboard_change(&mut self) {
            if let Some(f) = self.on_clipboard_change { self.rt.update(f); }
        }
        fn run_on_close_request(&mut self) -> Option<CloseResponse> {
            let f = self.on_close_request?;
            let mut resp = CloseResponse::Close;
            self.rt.update(|s, tx| resp = f(s, tx));
            Some(resp)
        }
        fn has_quit_request(&self) -> bool { self.on_quit_request.is_some() }
        fn run_on_quit_request(&mut self, reason: QuitReason) -> Option<QuitResponse> {
            let hook = self.on_quit_request?;
            let mut resp = QuitResponse::Quit;
            self.rt.update(|s, tx| resp = hook.call(s, reason, tx));
            Some(resp)
        }
        fn run_on_close(&mut self) {
            self.rt.close_shared_popups(); if let Some(f) = self.on_close { self.rt.update(f); }
        }
        fn run_on_quit(&mut self) {
            if let Some(f) = self.on_quit { self.rt.update(f); }
        }
        fn quit_cleanup_timeout(&self) -> Option<Duration> { self.on_quit_cleanup.map(|h| h.timeout) }
        fn keep_visible_during_quit_cleanup(&self) -> bool { self.keep_visible_during_quit_cleanup }
        fn run_on_quit_cleanup(&mut self, cleanup: QuitCleanup) {
            let Some(hook) = self.on_quit_cleanup.take() else { return };
            let mut token = Some(cleanup);
            self.rt.update(|s, tx| { if let Some(c) = token.take() { (hook.f)(s, c, tx); } });
        }
        fn run_open_url(&mut self, url: &str) {
            if let Some(f) = self.on_open_url { self.rt.update(|s, tx| f(s, url, tx)); }
        }
        fn run_open_files(&mut self, paths: &[PathBuf]) {
            if !paths.is_empty() && let Some(f) = self.on_open_files { self.rt.update(|s, tx| f(s, paths, tx)); }
        }
        fn run_service(&mut self, message: &str, input: &ServiceInput) {
            if !self.on_services.has(message) { return; }
            let on_services = &mut self.on_services;
            self.rt.update(|s, tx| on_services.dispatch(message, s, input, tx));
        }
        fn run_share(&mut self, content: &SharedContent) {
            if let Some(f) = self.on_share.as_ref() {
                let content = content.clone();
                self.rt.update(|s, tx| f(s, content, tx));
            }
        }
        fn drain_headless_updates(&mut self, drain_menus: &mut dyn FnMut()) {
            for f in self.shared.take_updates() { self.rt.update_if(f); drain_menus(); }
            if let Some(f) = self.on_share.as_ref() {
                for content in self.shared.core.take_shares() {
                    self.rt.update(|s, tx| f(s, content, tx));
                    drain_menus();
                }
            }
            self.rt.sync_shared_revision();
        }
        fn drain_desktop_updates(&mut self, drain_menus: &mut dyn FnMut()) -> WindowRequests {
            let reqs = self.shared.drain(|f| { self.rt.update_if(f); drain_menus(); });
            self.rt.sync_shared_revision();
            reqs
        }
        fn has_updates(&self) -> bool { self.shared.has_updates() || self.rt.is_shared_stale() }
        fn is_shared_stale(&self) -> bool { self.rt.is_shared_stale() }
        fn has_pending_shared_windows(&self) -> bool {
            !self.rt.core().host.pending_shared_windows.is_empty() || self.shared.has_shared_windows()
        }
        fn take_pending_shared_windows(&mut self) -> Vec<AnyWindowSpec> {
            let from_handle = self.shared.take_shared_windows();
            self.rt.take_pending_shared_windows(self.shared_waker.clone(), self.shared_defaults.as_ref(), from_handle)
        }
        fn settle_ready_timeout(&self) -> Option<Duration> { self.settle_ready.as_ref().map(|(t, _)| *t) }
        fn is_settle_ready(&mut self) -> bool {
            match self.settle_ready.as_mut() {
                Some((_, pred)) => self.rt.with_scoped_state_ref(|s| pred(s)),
                None => true,
            }
        }
        fn has_compositor(&self) -> bool { self.comp.is_some() }
        fn compositor_supports_cpu(&self) -> bool { self.comp.as_ref().is_some_and(|c| c.supports_cpu()) }
        #[cfg(not(target_arch = "wasm32"))]
        fn compositor_animating(&self) -> bool {
            self.comp.as_ref().is_some_and(|c| c.animating()) || self.rt.core().frame.compositor_redraw_requested()
        }
        fn compositor_features(&self) -> rune_gpu::Features {
            self.comp.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features())
        }
        fn render_compositor(&mut self, args: CompositorArgs<'_>) -> bool {
            let Some(comp) = self.comp.as_deref_mut() else { return false };
            self.rt.with_runtime_mut(|rt| render(Some(comp), rt, args))
        }
        fn render_cpu_compositor(&mut self, args: CpuCompositorArgs<'_>) -> CpuCompositorOutcome {
            let Some(comp) = self.comp.as_deref_mut() else {
                return CpuCompositorOutcome { painted: Err(crate::render::cpu_boot::NeedsGpu::Effect), animating: false };
            };
            self.rt.with_runtime_mut(|rt| render_cpu(Some(comp), rt, args))
        }
        fn release_compositor_gpu(&mut self) { if let Some(c) = self.comp.as_mut() { c.release_gpu(); } }
        fn drop_compositor(&mut self) { if let Some(mut c) = self.comp.take() { c.release_gpu(); } }
        fn compositor_summary(&mut self, device: &rune_gpu::Device) -> Option<String> {
            self.comp.as_mut().and_then(|c| c.summary(device))
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn text_idle_owed(&self) -> bool { self.rt.text_idle_owed() }
        #[cfg(not(target_arch = "wasm32"))]
        fn text_idle_turn(&mut self) -> bool { self.rt.text_idle_turn() }
    }

    impl<S: 'static> HostedWindowSource for Erased<S> {
        fn key(&self) -> &str { &self.spec.key }
        fn spec_size(&self) -> (f32, f32) { self.spec.app.spec.size }
        fn physical_size(&self) -> Option<(u32, u32)> { self.spec.options.physical_size }
        fn apply_physical_size(&mut self, scale: f32) {
            if let Some((w, h)) = self.spec.options.physical_size {
                self.spec.app.spec.size = (w as f32 / scale, h as f32 / scale);
            }
        }
        fn apply_pending_extra(&mut self) {
            let app = &mut self.spec.app;
            if let Some(after) = self.spec.options.apply_pending_extra(
                &mut app.macos_window, &mut app.windows_window, &mut app.linux_window, &mut app.resize_edges, &mut app.transient,
            ) {
                app.rest_after = after;
            }
            app.window_options.copy_runtime_overrides(&self.spec.options);
        }
        fn has_playground(&self) -> bool {
            self.spec.app.playground.as_ref().is_some_and(ErasedPlayground::is_enabled) && self.spec.app.attach_playground.is_some()
        }
        fn fit_content_height(&self) -> bool { self.spec.app.fit_content_height }
        fn web_document(&self) -> bool { self.spec.app.web_document }
        fn scene_names(&self) -> Vec<&'static str> { self.spec.app.spec.scenes.iter().map(|(name, _)| *name).collect() }
        fn take_story_manifest(&mut self) -> rune_json::Value {
            self.spec.app.playground.take().filter(ErasedPlayground::is_enabled)
                .map_or_else(|| rune_json::Value::Array(Vec::new()), |pg| pg.into_manifest(&self.spec.app.spec))
        }
        fn try_resolve_args(&mut self, inherited: Args) -> Result<Args, StartError> { self.spec.app.try_resolve_args(inherited) }
        fn build(self: Box<Self>, req: HostedBuildRequest<'_>, on_core: &mut dyn FnMut(&mut RuntimeCore)) -> Result<HostedBuiltWindow, StartError> {
            let Erased { spec: WindowSpec { key, mut app, options, .. }, handle, secondary } = *self;
            app.apply_launch_reason(crate::app::launch_reason());
            if req.sync_window_options { app.window_options = options.clone(); } else { app.window_options.copy_runtime_overrides(&options); }
            let shared_defaults = SharedWindowDefaults::from_app(&app);
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
            let overlay_defaults = req.attach_guards.then(|| crate::overlay::headless::overlay_defaults_from_app(&app));
            let observability = req.scope_observability.then(|| crate::frame::stage::new_host_observability(app.observability.take(), Some(&key)));
            let on_frame_observation = if req.take_observation_slot { app.observability.on_frame_observation.take().map(crate::frame::stage::ObservationSlot::new) } else { None };
            let (playground, attach_playground, shared_state) = (app.playground.take(), app.attach_playground, app.shared_state.take());
            let (native, initial_gpu, frame_sink, gpu_frame_sink, comp) = (std::mem::take(&mut app.macos_window), app.gpu.take().map(Arc::new), app.frame_sink.take(), app.gpu_frame_sink.take(), app.compositor.take());
            let (on_ready, on_frame_encoded, on_share, on_services, settle_ready) = (app.on_ready.take().filter(|_| req.keep_on_ready), app.on_frame_encoded.take(), app.on_share.take(), std::mem::take(&mut app.on_services), app.settle_ready.take());
            let (chrome, titlebar, fit_height, centered, color_scheme, resize_anchor, aspect_ratio, keep_awake, inhibit_shortcuts, cpu_first, open, keep_running) = (app.chrome, app.titlebar, app.fit_content_height, app.placement.centered, app.color_scheme, app.resize_anchor, app.aspect_ratio, app.keep_awake, app.inhibit_shortcuts, app.cpu_first, app.open, app.keep_running);
            let (on_close_request, on_quit_request, on_close, on_quit, on_quit_cleanup, keep_visible_during_quit_cleanup, on_reopen, on_power, on_clipboard_change, on_open_url, on_open_files) = (app.on_close_request, app.on_quit_request, app.on_close, app.on_quit, app.on_quit_cleanup, app.keep_visible_during_quit_cleanup, app.on_reopen, app.on_power, app.on_clipboard_change, app.on_open_url, app.on_open_files);
            let (spec, mut rt, shared, shortcuts, menus) = {
                let _startup = observability.as_ref().map(|o| o.scope_stages(None));
                let (spec, state, shared, mut runtime) = app.try_into_parts(req.scene).map_err(StartError::Headless)?;
                runtime.respect_user_font_smoothing = false;
                if let Some(mode) = req.font_smoothing { runtime.font_smoothing = mode; }
                let setup_waker: Waker = if req.connect_shared {
                    shared.core.connect(req.waker.clone());
                    let core = Arc::clone(&shared.core);
                    Arc::new(move || core.wake_app())
                } else { req.waker.clone() };
                let (shortcuts, mut menus) = if req.attach_guards { (Some(ShortcutsGuard::attach(&shared, req.waker.clone(), true, false)), Some(MenuGuard::attach(&shared, true))) } else { (None, None) };
                let mut rt = runtime_for_configured(&spec, state, req.size, Env::new(req.dark, req.scale), setup_waker, Some(runtime));
                if req.connect_shared { rt.set_live_waker(req.waker.clone()); }
                if let Some(menus) = menus.as_mut() { menus.sync_app_menu_title(rt.core_mut()); }
                (spec, rt, shared, shortcuts, menus)
            };
            on_core(rt.core_mut());
            if let Some(attach) = attach_playground { attach(&mut rt, playground, &spec, req.playground, req.variant, false).map_err(StartError::Headless)?; }
            #[cfg(feature = "hot")]
            let state_addr = format!("{:p}", crate::runtime::handler_state_ref(&rt.state) as *const dyn std::any::Any as *const ());
            #[cfg(not(target_arch = "wasm32"))] if let Some(h) = &handle { h.bind_update_sink(shared.core.id(), &shared); }
            let (shared_core, shortcuts_core, min_size) = (shared.core.clone(), shared.shortcuts.core_arc(), spec.min_size);
            let rt = match shared_state {
                Some(ss) => HostRuntime::from_owned_with_shared(rt, ss, req.waker.clone(), shared_defaults.clone()),
                None => HostRuntime::Owned(rt),
            };
            let app = Box::new(TypedHostedApp { rt, shared, shared_waker: req.waker, shared_defaults: Some(shared_defaults), comp, on_close_request, on_quit_request, on_close, on_quit, on_quit_cleanup, keep_visible_during_quit_cleanup, on_reopen, on_power, on_clipboard_change, on_open_url, on_open_files, on_share, on_services, settle_ready });
            Ok(HostedBuiltWindow { key, app, handle, secondary, options, shared_core, shortcuts_core, shortcuts, menus, #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] overlay_defaults, native, chrome, titlebar, fit_height, centered, color_scheme, resize_anchor, aspect_ratio, keep_awake, inhibit_shortcuts, cpu_first, open, keep_running, min_size, initial_gpu, frame_sink, gpu_frame_sink, on_ready, on_frame_encoded, observability, on_frame_observation, #[cfg(feature = "hot")] state_addr })
        }
    }

    impl<S: 'static> HostedSharedSource for ErasedShared<S> {
        fn key(&self) -> &str { &self.spec.key }
        fn spec_size(&self) -> (f32, f32) { self.spec.size }
        fn physical_size(&self) -> Option<(u32, u32)> { self.spec.options.physical_size }
        fn build(self: Box<Self>, req: HostedBuildRequest<'_>, on_core: &mut dyn FnMut(&mut RuntimeCore)) -> HostedBuiltWindow {
            let ErasedShared { mut spec, shared_state, handle } = *self;
            let defaults = shared_state.defaults_clone::<SharedWindowDefaults>();
            let color_scheme = spec.color_scheme.unwrap_or(defaults.color_scheme);
            let shared: Arc<Shared<S>> = Arc::default();
            if req.connect_shared { shared.core.connect(req.waker.clone()); }
            #[cfg(not(target_arch = "wasm32"))] handle.bind_update_sink(defaults.owner_app_id, &shared);
            let shortcuts = ShortcutsGuard::attach(&shared, req.waker.clone(), true, false);
            let menus = MenuGuard::attach(&shared, true);
            let on_frame_stage = if req.scope_observability { spec.on_frame_stage.take() } else { None }.map(|(gate, mut f)| crate::frame::stage::StageRegistration { gate, hook: Box::new(move |e: &crate::FrameStageEvent| f(e)) });
            let obs_reg = if req.scope_observability || req.take_observation_slot { spec.on_frame_observation.take() } else { None }.map(|(gate, mut f)| crate::frame::stage::ObservationRegistration { gate, hook: Box::new(move |e: crate::FrameObservation<'_>| f(e)) });
            let (observability, on_frame_observation) = if req.scope_observability {
                (Some(crate::frame::stage::new_host_observability(crate::frame::stage::WindowObservability { on_frame_stage, on_frame_observation: obs_reg, ..Default::default() }, Some(&spec.key))), None)
            } else { (None, obs_reg.map(crate::frame::stage::ObservationSlot::new)) };
            let on_frame_encoded = spec.on_frame_encoded.take().map(|mut f| Box::new(move |e: &crate::FrameEncoded| f(e)) as crate::frame::encoded::OnFrameEncoded);
            let mut shared_rt = {
                let _startup = observability.as_ref().map(|o| o.scope_stages(None));
                shared_runtime_for_spec(&spec, shared_state, req.size, Env::new(req.dark, req.scale), req.waker.clone(), req.font_smoothing, false)
            };
            on_core(shared_rt.core_mut());
            let (shared_core, shortcuts_core) = (shared.core.clone(), shared.shortcuts.core_arc());
            let comp = spec.take_compositor();
            let on_ready = spec.on_ready.take().filter(|_| req.keep_on_ready).map(|mut f| Box::new(move |h: &WindowHandle| f(h)) as crate::app::OnWindow);
            let app = Box::new(TypedHostedApp { rt: HostRuntime::Shared(shared_rt), shared, shared_waker: req.waker, shared_defaults: Some(defaults), comp, on_close_request: spec.on_close_request, on_quit_request: None, on_close: spec.on_close, on_quit: None, on_quit_cleanup: None, keep_visible_during_quit_cleanup: false, on_reopen: None, on_power: None, on_clipboard_change: None, on_open_url: None, on_open_files: None, on_share: None, on_services: Default::default(), settle_ready: None });
            HostedBuiltWindow { key: spec.key, app, handle: Some(handle), secondary: true, options: spec.options, shared_core, shortcuts_core, shortcuts: Some(shortcuts), menus: Some(menus), #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] overlay_defaults: None, native: spec.macos_window, chrome: spec.chrome, titlebar: spec.titlebar, fit_height: spec.fit_content_height, centered: spec.placement.centered, color_scheme, resize_anchor: spec.resize_anchor, aspect_ratio: spec.aspect_ratio, keep_awake: false, inhibit_shortcuts: spec.inhibit_shortcuts, cpu_first: crate::CpuFirst::Auto, open: true, keep_running: spec.keep_running, min_size: spec.min_size, initial_gpu: None, frame_sink: None, gpu_frame_sink: None, on_ready, on_frame_encoded, observability, on_frame_observation, #[cfg(feature = "hot")] state_addr: String::new() }
        }
    }
}
