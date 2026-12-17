//! `--html`: the app's page as static HTML and CSS, laid out without a GPU, for a web app's
//! first paint and for readers that never run its wasm.

use super::*;
use crate::runtime::web_export::{ExportNode, page_with_count};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::runtime::web_export::{BODY_MARK, CSS_MARK};

/// How long the scene may animate before it is taken as it stands, in frames at 60 Hz.
#[doc(hidden)] pub const SETTLE_FRAMES: usize = 240;

#[doc(hidden)] pub struct ExportPlan {
    #[doc(hidden)] pub out: PathBuf,
    #[doc(hidden)] pub widths: Vec<f32>,
    #[doc(hidden)] pub height: f32,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub dark: bool,
    #[doc(hidden)] pub template: String,
    #[doc(hidden)] pub playground_stage: bool,
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn export_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

#[doc(hidden)] pub fn prepare_export(spec_size: (f32, f32), args: &Args) -> Result<ExportPlan, String> {
    let out = args.html.clone().expect("--html");
    let base_size = args.stage.or(args.size).unwrap_or(spec_size);
    let mut widths = if args.html_widths.is_empty() { vec![base_size.0] } else { args.html_widths.clone() };
    rune_core::sort::small_sort_unstable_by(&mut widths, |a, b| a.total_cmp(b).is_lt());
    widths.dedup();
    let height = base_size.1;
    let scale = args.scale.unwrap_or(2.0);
    let dark = args.theme.as_deref() != Some("light");
    let template = match &args.html_template {
        Some(path) => std::fs::read_to_string(path).map_err(|e| export_err(format_args!("--html-template {}: {e}", path.display())))?,
        None => DEFAULT_TEMPLATE.to_owned(),
    };
    Ok(ExportPlan { out, widths, height, scale, dark, template, playground_stage: args.playground.is_some() })
}

#[inline]
#[doc(hidden)] pub fn export<S: 'static>(mut app: crate::app::App<S>, window_key: &str, args: &Args) -> Result<(), StartError> {
    let plan = prepare_export(app.spec.size, args).map_err(StartError::Window)?;
    let (fit_height, document) = (app.fit_content_height, app.web_document);
    let (playground, attach_playground) = (app.playground.take(), app.attach_playground);
    if args.playground.is_some()
        && !(playground.as_ref().is_some_and(crate::app::tooling_hooks::ErasedPlayground::is_enabled) && attach_playground.is_some())
    {
        return Err(StartError::Headless("--playground requires an enabled App::playground".into()));
    }
    rune_host::app::headless_run::note_headless_runtime();
    let (spec, state, _shared, mut runtime) = app.try_into_parts(args.scene.as_deref()).map_err(StartError::Headless)?;
    runtime.respect_user_font_smoothing = false;
    let mut rt = runtime_for_configured(&spec, state, (plan.widths[0], plan.height), Env::new(plan.dark, plan.scale), std::sync::Arc::new(|| {}), Some(runtime));
    rt.core_mut().set_window_key(Some(window_key));
    args.apply_accessibility_preferences(rt.core_mut());
    if let Some(attach) = attach_playground {
        attach(&mut rt, playground, &spec, args.playground.clone(), args.variant.clone(), false)
            .map_err(StartError::Headless)?;
    }
    let (core, mut driver) = rt.split_mut();
    export_core(core, &mut driver, fit_height, document, plan).map_err(StartError::Window)
}

#[doc(hidden)] pub fn export_core(
    core: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
    fit_height: bool,
    document: bool,
    plan: ExportPlan,
) -> Result<(), String> {
    core.host.set_fit_height(fit_height);
    if document { core.page_mode(); }
    let mut taken: Vec<(f32, Vec<ExportNode>)> = Vec::with_capacity(plan.widths.len());
    for &w in &plan.widths {
        let viewport = if plan.playground_stage {
            app.playground()
                .map_or((w, plan.height), |pg| pg.window_size_for_stage((w, plan.height)))
        } else {
            (w, plan.height)
        };
        core.set_viewport(viewport, plan.scale);
        settle_core(core, app);
        let nodes = if plan.playground_stage {
            core.export_stage_nodes()
        } else {
            core.export_nodes()
        };
        taken.push((w, nodes));
    }
    let (body, css, count) = page_with_count(&taken);
    std::fs::write(&plan.out, fill(&plan.template, &css, &body)).map_err(|e| export_err(format_args!("--html {}: {e}", plan.out.display())))?;
    eprintln!("rune: wrote {} ({count} elements, widths {:?})", plan.out.display(), plan.widths);
    Ok(())
}

/// Lands entrance motion and anything the first frames start, then steps until the scene is at
/// rest or `SETTLE_FRAMES` pass (a looping animation is taken where it is).
#[doc(hidden)] pub fn settle_core(core: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver) {
    let opening_playground = app.playground().is_some_and(crate::runtime::driver::PlaygroundDriver::has_pending);
    core.settle_all();
    core.frame(app, 0.0);
    if opening_playground {
        core.frame(app, 0.0);
    }
    for _ in 0..SETTLE_FRAMES {
        if !core.animating && !core.stale() { break; }
        core.frame(app, 1.0 / 60.0);
    }
}

/// Puts the stylesheet and the body into `template` at `<!-- rune:css -->` and
/// `<!-- rune:body -->`; without those markers, before `</head>` and after `<body…>`.
#[doc(hidden)] pub fn fill(template: &str, css: &str, body: &str) -> String {
    crate::runtime::web_export::fill_template(template, css, body)
}

#[doc(hidden)] pub const DEFAULT_TEMPLATE: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><style>:root{--rune-sans:system-ui,sans-serif;--rune-mono:ui-monospace,monospace}body{margin:0}</style><!-- rune:css --></head><body><!-- rune:body --></body></html>";
