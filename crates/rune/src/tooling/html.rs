//! `--html`: the app's page as static HTML and CSS, laid out without a GPU, for a web app's
//! first paint and for readers that never run its wasm.

use super::*;
use crate::runtime::web_export::{ExportNode, page};

/// How long the scene may animate before it is taken as it stands, in frames at 60 Hz.
const SETTLE_FRAMES: usize = 240;

struct ExportPlan {
    out: PathBuf,
    widths: Vec<f32>,
    height: f32,
    scale: f32,
    dark: bool,
    template: String,
}

fn prepare_export(spec_size: (f32, f32), args: &Args) -> Result<ExportPlan, String> {
    let out = args.html.clone().expect("--html");
    let mut widths = if args.html_widths.is_empty() { vec![args.size.unwrap_or(spec_size).0] } else { args.html_widths.clone() };
    widths.sort_by(f32::total_cmp);
    widths.dedup();
    let height = args.size.unwrap_or(spec_size).1;
    let scale = args.scale.unwrap_or(2.0);
    let dark = args.theme.as_deref() != Some("light");
    let template = match &args.html_template {
        Some(path) => std::fs::read_to_string(path).map_err(|e| format!("--html-template {}: {e}", path.display()))?,
        None => DEFAULT_TEMPLATE.to_owned(),
    };
    Ok(ExportPlan { out, widths, height, scale, dark, template })
}

#[inline]
pub(crate) fn export<S: 'static>(app: crate::app::App<S>, window_key: &str, args: &Args) -> Result<(), StartError> {
    let plan = prepare_export(app.spec.size, args).map_err(StartError::Window)?;
    let (fit_height, document) = (app.fit_content_height, app.web_document);
    crate::credentials::note_headless_runtime();
    let (spec, state, _shared, mut runtime) = app.try_into_parts(args.scene.as_deref()).map_err(StartError::Headless)?;
    runtime.respect_user_font_smoothing = false;
    let mut rt = runtime_for_configured(&spec, state, (plan.widths[0], plan.height), Env::new(plan.dark, plan.scale), std::sync::Arc::new(|| {}), Some(runtime));
    rt.core_mut().set_window_key(Some(window_key));
    args.apply_accessibility_preferences(rt.core_mut());
    let (core, mut driver) = rt.split_mut();
    export_core(core, &mut driver, fit_height, document, plan).map_err(StartError::Window)
}

fn export_core(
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
        core.set_viewport((w, plan.height), plan.scale);
        settle_core(core, app);
        taken.push((w, core.export_nodes()));
    }
    let (body, css) = page(&taken);
    std::fs::write(&plan.out, fill(&plan.template, &css, &body)).map_err(|e| format!("--html {}: {e}", plan.out.display()))?;
    eprintln!("rune: wrote {} ({} elements, widths {:?})", plan.out.display(), taken[0].1.len(), plan.widths);
    Ok(())
}

/// Lands entrance motion and anything the first frames start, then steps until the scene is at
/// rest or `SETTLE_FRAMES` pass (a looping animation is taken where it is).
pub(crate) fn settle_core(core: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver) {
    core.settle_all();
    core.frame(app, 0.0);
    for _ in 0..SETTLE_FRAMES {
        if !core.animating && !core.stale() { break; }
        core.frame(app, 1.0 / 60.0);
    }
}

/// Puts the stylesheet and the body into `template` at `<!-- rune:css -->` and
/// `<!-- rune:body -->`; without those markers, before `</head>` and after `<body…>`.
pub(crate) fn fill(template: &str, css: &str, body: &str) -> String {
    let style = format!("<style data-rune-static>{css}</style>");
    let with_css = if template.contains(CSS_MARK) {
        template.replacen(CSS_MARK, &style, 1)
    } else if let Some(at) = template.find("</head>") {
        format!("{}{style}{}", &template[..at], &template[at..])
    } else {
        format!("{style}{template}")
    };
    if with_css.contains(BODY_MARK) { return with_css.replacen(BODY_MARK, body, 1); }
    let at = with_css.find("<body").and_then(|b| with_css[b..].find('>').map(|e| b + e + 1));
    match at {
        Some(at) => format!("{}{body}{}", &with_css[..at], &with_css[at..]),
        None => format!("{with_css}{body}"),
    }
}

const CSS_MARK: &str = "<!-- rune:css -->";
const BODY_MARK: &str = "<!-- rune:body -->";

const DEFAULT_TEMPLATE: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><style>:root{--rune-sans:system-ui,sans-serif;--rune-mono:ui-monospace,monospace}body{margin:0}</style><!-- rune:css --></head><body><!-- rune:body --></body></html>";

#[cfg(test)]
#[path = "html_tests.rs"]
mod tests;
