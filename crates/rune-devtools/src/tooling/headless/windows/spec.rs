//! Bridges [`crate::AnyWindowSpec`] (lowered via
//! [`crate::window::tooling_hooks::ErasedHeadlessSpec`]) into
//! [`HostedWindow`](super::HostedWindow) and standalone headless execution.
//!
//! Exposes [`AnyWindowSpecHeadlessExt`] so callers lower `crate::AnyWindowSpec` without an
//! inherent `impl` outside its defining crate.

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "devtools"),
    test, feature = "test-hooks",
))]
#[cfg_attr(
    not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")),
    allow(dead_code)
)]
#[doc(hidden)] pub mod active {
    use std::path::PathBuf;
    use std::sync::Arc;

    use crate::app::{Args, StartError};
    use crate::runtime::{AppDriver, RuntimeCore};
    use crate::tooling::HeadlessWake;
    use crate::window::tooling_hooks::{
        ErasedHeadlessSpec, HostedBuildRequest, HostedWindowSource,
    };
    use crate::window::{Life, Sight};

    use super::super::super::app::{ErasedHostedApp, HeadlessApp};
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    use super::super::super::headless_overlay_standalone;
    use super::super::super::plan as headless_plan;
    use super::super::super::run_headless_pool;
    use super::super::{HostedWindow, OpenedGuard, inherited_headless_args};

    fn notify_ready() {
        #[cfg(not(target_arch = "wasm32"))]
        super::super::super::signal_process_headless_ready();
    }

    const DEFAULT_HTML_TEMPLATE: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><style>:root{--rune-sans:system-ui,sans-serif;--rune-mono:ui-monospace,monospace}body{margin:0}</style><!-- rune:css --></head><body><!-- rune:body --></body></html>";

    #[cold]
    #[inline(never)]
    fn shared_standalone_headless_error(key: &str) -> StartError {
        StartError::Headless(format!(
            "shared window {key:?} must run alongside its primary window"
        ))
    }

    fn playground_stage_size(
        app: &mut dyn crate::window::tooling_hooks::HostedWindowBackend,
        stage: (f32, f32),
    ) -> Option<(f32, f32)> {
        let mut window = None;
        app.with_driver(&mut |_, driver| {
            window = driver.playground().map(|p| p.window_size_for_stage(stage));
        });
        window
    }

    impl HostedWindow {
        #[allow(clippy::too_many_arguments)]
        #[doc(hidden)] pub fn from_erased_source(
            mut source: Box<dyn HostedWindowSource>,
            args: &Args,
            selected: bool,
            apply_scene: bool,
            scale: f32,
            dark: bool,
            wake: HeadlessWake,
        ) -> Result<Self, StartError> {
            let own =
                source.try_resolve_args(inherited_headless_args(args, selected, apply_scene))?;
            let spec_size = source.spec_size();
            let physical_size = source.physical_size();
            let mut size = if selected {
                own.size
                    .or_else(|| physical_size.map(|(w, h)| (w as f32 / scale, h as f32 / scale)))
                    .unwrap_or(spec_size)
            } else {
                physical_size
                    .map(|(w, h)| (w as f32 / scale, h as f32 / scale))
                    .unwrap_or(spec_size)
            };
            let key = source.key().to_owned();
            rune_host::app::headless_run::note_headless_runtime();
            rune_host::app::headless_run::set_headless_popup_viewport(Some((size.0, size.1, scale)));
            let mut built = source.build(
                HostedBuildRequest {
                    scene: own.scene.as_deref(),
                    size,
                    scale,
                    dark,
                    font_smoothing: own.font_smoothing.or(args.font_smoothing),
                    waker: wake.waker(),
                    connect_shared: true,
                    attach_guards: true,
                    keep_on_ready: args.realtime || args.headless_inspect_socket(),
                    sync_window_options: true,
                    scope_observability: true,
                    take_observation_slot: false,
                    playground: own.playground.clone(),
                    variant: own.variant.clone(),
                },
                &mut |core| {
                    core.set_window_key(Some(&key));
                    own.apply_accessibility_preferences_with(args, core);
                },
            )?;
            if selected
                && own.playground.is_some()
                && let Some(stage) = own.stage
                && let Some(window) = playground_stage_size(built.app.as_mut(), stage)
            {
                size = window;
                built.app.rt_mut().set_viewport(size, scale);
                rune_host::app::headless_run::set_headless_popup_viewport(Some((size.0, size.1, scale)));
            }
            let transparent = built.options.transparent;
            let on_top = built.options.always_on_top;
            let keep_running = built.keep_running || built.secondary;
            let mut typed: Box<dyn HeadlessApp> = Box::new(ErasedHostedApp(built.app));
            typed
                .rt_mut()
                .headless_chrome(built.chrome, built.titlebar, built.options.borderless);
            typed.rt_mut().transparent = transparent;
            typed.rt_mut().host.set_fit_height(built.fit_height);
            typed.rt_mut().host.set_color_scheme(built.color_scheme);
            typed.rt_mut().host.set_resize_anchor(built.resize_anchor);
            if let Some(bars) = own.scroll_bars.or(args.scroll_bars) {
                typed.rt_mut().set_system_scroll_bars(bars);
            }
            let limits = (
                built
                    .options
                    .min_size
                    .or(built.min_size)
                    .unwrap_or((0.0, 0.0)),
                built.options.max_size,
            );
            if built.fit_height {
                let height = crate::window::frame::clamp_size(
                    (size.0, typed.content_height()),
                    limits.0,
                    limits.1,
                )
                .1;
                typed.rt_mut().set_viewport((size.0, height), scale);
            }
            if args.tree.is_some() {
                typed.rt_mut().enable_key_warnings();
            }
            let has_comp = typed.has_compositor();
            typed.rt_mut().track_marks = has_comp;
            let visible = built.options.visible && built.open;
            typed.set_live_visible(visible);
            built.shared_core.set_visible(visible);
            let resize_from = typed.rt().window_viewport();
            let life = if visible {
                Life::Shown { sight: Sight::Seen }
            } else {
                Life::Unopened
            };
            Ok(Self {
                key: built.key,
                app: typed,
                handle: built.handle,
                shared_core: built.shared_core,
                shortcuts_core: built.shortcuts_core,
                shortcuts: built
                    .shortcuts
                    .expect("hosted window attaches shortcuts guard"),
                menus: built.menus.expect("hosted window attaches menu guard"),
                transparent,
                cpu_first: built.cpu_first,
                resize_anchor: built.resize_anchor,
                app_options: built.options,
                keep_running,
                on_top,
                #[cfg(not(any(
                    target_arch = "wasm32",
                    target_os = "ios",
                    target_os = "android"
                )))]
                overlay_defaults: built.overlay_defaults,
                initial_gpu: built.initial_gpu,
                frame_sink: built.frame_sink,
                gpu_frame_sink: built.gpu_frame_sink,
                on_ready: built.on_ready,
                on_frame_encoded: built.on_frame_encoded,
                observability: built
                    .observability
                    .expect("hosted window builds observability"),
                life,
                size,
                limits,
                frame_anim: None,
                idle: true,
                early_place: None,
                placed: None,
                resize_from,
                opened_on_frame: None,
                last_down: (0.0, 0.0),
                drag_target: None,
                quit_hook_ran: false,
                #[cfg(all(
                    not(target_arch = "wasm32"),
                    any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks")
                ))]
                inspect: Default::default(),
            })
        }
    }

    struct HtmlExportPlan {
        out: PathBuf,
        widths: Vec<f32>,
        height: f32,
        scale: f32,
        dark: bool,
        template: String,
        playground_stage: bool,
    }

    fn prepare_html_export(spec_size: (f32, f32), args: &Args) -> Result<HtmlExportPlan, String> {
        let out = args.html.clone().expect("--html");
        let base_size = args.stage.or(args.size).unwrap_or(spec_size);
        let mut widths = if args.html_widths.is_empty() {
            vec![base_size.0]
        } else {
            args.html_widths.clone()
        };
        rune_core::sort::small_sort_unstable_by(&mut widths, |a, b| a.total_cmp(b).is_lt());
        widths.dedup();
        let height = base_size.1;
        let scale = args.scale.unwrap_or(2.0);
        let dark = args.theme.as_deref() != Some("light");
        let template = match &args.html_template {
            Some(path) => std::fs::read_to_string(path)
                .map_err(|e| format!("--html-template {}: {e}", path.display()))?,
            None => DEFAULT_HTML_TEMPLATE.to_owned(),
        };
        Ok(HtmlExportPlan {
            out,
            widths,
            height,
            scale,
            dark,
            template,
            playground_stage: args.playground.is_some(),
        })
    }

    fn export_html_core(
        core: &mut RuntimeCore,
        app: &mut dyn AppDriver,
        fit_height: bool,
        document: bool,
        plan: &HtmlExportPlan,
    ) -> Result<(), String> {
        core.host.set_fit_height(fit_height);
        if document {
            core.page_mode();
        }
        let mut taken: Vec<(f32, Vec<crate::runtime::web_export::ExportNode>)> =
            Vec::with_capacity(plan.widths.len());
        for &w in &plan.widths {
            let viewport = if plan.playground_stage {
                app.playground().map_or((w, plan.height), |pg| {
                    pg.window_size_for_stage((w, plan.height))
                })
            } else {
                (w, plan.height)
            };
            core.set_viewport(viewport, plan.scale);
            crate::tooling::html::settle_core(core, app);
            let nodes = if plan.playground_stage {
                core.export_stage_nodes()
            } else {
                core.export_nodes()
            };
            taken.push((w, nodes));
        }
        let (body, css, count) = crate::runtime::web_export::page_with_count(&taken);
        std::fs::write(
            &plan.out,
            crate::tooling::html::fill(&plan.template, &css, &body),
        )
        .map_err(|e| format!("--html {}: {e}", plan.out.display()))?;
        eprintln!(
            "rune: wrote {} ({count} elements, widths {:?})",
            plan.out.display(),
            plan.widths
        );
        Ok(())
    }

    fn export_erased_html(
        source: Box<dyn HostedWindowSource>,
        args: &Args,
    ) -> Result<(), StartError> {
        let plan = prepare_html_export(source.spec_size(), args).map_err(StartError::Window)?;
        let (fit_height, document) = (source.fit_content_height(), source.web_document());
        if args.playground.is_some() && !source.has_playground() {
            return Err(StartError::Headless(
                "--playground requires an enabled App::playground".into(),
            ));
        }
        let key = source.key().to_owned();
        rune_host::app::headless_run::note_headless_runtime();
        rune_host::app::headless_run::set_headless_popup_viewport(Some((plan.widths[0], plan.height, plan.scale)));
        let mut built = source.build(
            HostedBuildRequest {
                scene: args.scene.as_deref(),
                size: (plan.widths[0], plan.height),
                scale: plan.scale,
                dark: plan.dark,
                font_smoothing: None,
                waker: Arc::new(|| {}),
                connect_shared: false,
                attach_guards: false,
                keep_on_ready: false,
                sync_window_options: false,
                scope_observability: false,
                take_observation_slot: false,
                playground: args.playground.clone(),
                variant: args.variant.clone(),
            },
            &mut |core| {
                core.set_window_key(Some(&key));
                args.apply_accessibility_preferences(core);
            },
        )?;
        let mut outcome = Ok(());
        built.app.with_driver(&mut |core, app| {
            outcome = export_html_core(core, app, fit_height, document, &plan);
        });
        outcome.map_err(StartError::Window)
    }

    fn list_erased_discovery(
        source: &mut dyn HostedWindowSource,
        args: &Args,
    ) -> Result<bool, String> {
        if let Some(path) = &args.list_stories {
            use std::io::Write as _;
            let stories = source.take_story_manifest();
            if let Some(path) = path {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| crate::tooling::path_error(parent, &e))?;
                }
                let bytes = rune_json::to_vec_pretty(&stories)
                    .map_err(|e| crate::tooling::path_error(path, &e))?;
                std::fs::write(path, bytes).map_err(|e| crate::tooling::path_error(path, &e))?;
            } else {
                let stdout = std::io::stdout();
                let mut bytes = rune_json::to_vec_pretty(&stories).map_err(|e| e.to_string())?;
                bytes.push(b'\n');
                let mut writer = stdout.lock();
                writer.write_all(&bytes).and_then(|()| writer.flush()).map_err(|e| e.to_string())?;
            }
            return Ok(true);
        }
        if args.list_scenes {
            let scenes = source.scene_names();
            if args.json {
                println!("{}", rune_json::json!(scenes));
            } else {
                for name in scenes {
                    println!("{name}");
                }
            }
            return Ok(true);
        }
        Ok(false)
    }

    #[cfg(feature = "hot")]
    #[doc(hidden)] pub mod hot_snap {
        use std::sync::Arc;

        use crate::app::{Args, StartError};
        use crate::window::tooling_hooks::{HostedBuildRequest, HostedWindowSource};

        #[doc(hidden)] pub fn snap_erased_window(
            source: Box<dyn HostedWindowSource>,
            args: Args,
        ) -> Result<(), StartError> {
            assert!(
                crate::hot::enabled(),
                "--snap-on-patch requires --hot or RUNE_HOT=1 (use scripts/rune-dev)"
            );
            rune_host::app::headless_run::note_headless_runtime();
            let size = args.size.unwrap_or_else(|| source.spec_size());
            let scale = args.scale.unwrap_or(2.0);
            rune_host::app::headless_run::set_headless_popup_viewport(Some((size.0, size.1, scale)));
            let dark = args.theme.as_deref() != Some("light");
            let (wake, sleep) = std::sync::mpsc::sync_channel(1);
            let mut built = source.build(
                HostedBuildRequest {
                    scene: args.scene.as_deref(),
                    size,
                    scale,
                    dark,
                    font_smoothing: args.font_smoothing,
                    waker: Arc::new(move || {
                        wake.try_send(()).ok();
                    }),
                    connect_shared: false,
                    attach_guards: false,
                    keep_on_ready: false,
                    sync_window_options: false,
                    scope_observability: false,
                    take_observation_slot: false,
                    playground: None,
                    variant: None,
                },
                &mut |_| {},
            )?;
            let state_addr = built.state_addr;
            built.app.with_driver(&mut |core, app| {
                crate::hot::headless_core_ref(core, app, &state_addr, size, scale, &args, &sleep);
            });
            Ok(())
        }
    }

    fn run_erased_window(
        mut source: Box<dyn HostedWindowSource>,
        args: Args,
        scale: f32,
    ) -> Result<(), StartError> {
        let _opened = OpenedGuard::new();
        let target_is_self = args.window.as_deref().is_none_or(|k| k == source.key());
        if target_is_self {
            source.apply_physical_size(scale);
            if args.html.is_some() {
                export_erased_html(source, &args)?;
                notify_ready();
                return Ok(());
            }
            if list_erased_discovery(source.as_mut(), &args).map_err(StartError::Headless)? {
                notify_ready();
                return Ok(());
            }
            if args.plan.is_some() {
                headless_plan::run_erased(source, args, scale)?;
                notify_ready();
                return Ok(());
            }
            #[cfg(feature = "hot")]
            if args.snap_on_patch.is_some() {
                hot_snap::snap_erased_window(source, args)?;
                notify_ready();
                return Ok(());
            }
        } else if args.html.is_some()
            || args.list_scenes
            || args.list_stories.is_some()
            || args.plan.is_some()
        {
            return Err(StartError::Headless(format!(
                "no window {:?}; use --list-windows",
                args.window.as_deref().unwrap_or("")
            )));
        }
        let initial_size = args.size.unwrap_or_else(|| source.spec_size());
        run_headless_pool(args, scale, initial_size, move |args, scale, dark, wake| {
            Ok(vec![HostedWindow::from_erased_source(
                source,
                args,
                target_is_self,
                true,
                scale,
                dark,
                wake,
            )?])
        })
    }

    impl super::AnyWindowSpecHeadlessExt for crate::AnyWindowSpec {
        fn headless(self, args: Args, scale: f32) -> Result<(), StartError> {
            match self.into_headless_spec() {
                ErasedHeadlessSpec::Window(source) => run_erased_window(source, args, scale),
                ErasedHeadlessSpec::Shared(source) => {
                    Err(shared_standalone_headless_error(source.key()))
                }
                #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
                ErasedHeadlessSpec::Overlay(host) => headless_overlay_standalone(host, args, scale),
            }
        }

        fn into_headless(
            self,
            args: &Args,
            selected: bool,
            apply_scene: bool,
            scale: f32,
            dark: bool,
            wake: HeadlessWake,
        ) -> Result<HostedWindow, StartError> {
            match self.into_headless_spec() {
                ErasedHeadlessSpec::Window(source) => HostedWindow::from_erased_source(
                    source,
                    args,
                    selected,
                    apply_scene,
                    scale,
                    dark,
                    wake,
                ),
                ErasedHeadlessSpec::Shared(source) => Ok(HostedWindow::from_erased_shared(
                    source, args, selected, scale, dark, wake,
                )),
                #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
                ErasedHeadlessSpec::Overlay(host) => {
                    HostedWindow::from_overlay(host, args, selected, apply_scene, scale, dark, wake)
                }
            }
        }
    }
}

/// Lowers [`crate::AnyWindowSpec`] into standalone or pooled headless runs.
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub trait AnyWindowSpecHeadlessExt {
    /// Render this window headless; `scale` converts a physical size option to points.
    fn headless(self, args: crate::app::Args, scale: f32) -> Result<(), crate::app::StartError>;
    /// Build this window as a hosted window inside a non-`--desktop` headless run.
    #[allow(clippy::too_many_arguments)]
    fn into_headless(
        self,
        args: &crate::app::Args,
        selected: bool,
        apply_scene: bool,
        scale: f32,
        dark: bool,
        wake: crate::tooling::HeadlessWake,
    ) -> Result<super::HostedWindow, crate::app::StartError>;
}

#[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")))]
#[allow(dead_code)]
#[cold]
#[inline(never)]
fn without_tooling_error() -> crate::app::StartError {
    crate::app::StartError::Window(crate::app::WITHOUT_TOOLING.into())
}

#[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")))]
impl AnyWindowSpecHeadlessExt for crate::AnyWindowSpec {
    fn headless(self, _: crate::app::Args, _: f32) -> Result<(), crate::app::StartError> {
        Err(without_tooling_error())
    }
    fn into_headless(
        self,
        _: &crate::app::Args,
        _: bool,
        _: bool,
        _: f32,
        _: bool,
        _: crate::tooling::HeadlessWake,
    ) -> Result<super::HostedWindow, crate::app::StartError> {
        Err(without_tooling_error())
    }
}
