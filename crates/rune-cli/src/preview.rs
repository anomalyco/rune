#![forbid(unsafe_code)]

//! `rune preview --story <name>`: builds and verifies offline, static-first, content-addressed
//! story preview bundles with optional baseline comparison and on-demand standalone interactive
//! story WASM activation.

mod cli_args;
mod interactive;
mod io;
mod pipeline;

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::CliError;
use crate::args::usage_fmt;
use crate::git_rev;

pub use cli_args::PreviewArgs;
pub(crate) use cli_args::{PREVIEW_HELP, parse_preview};
use io::LoadedSide;
pub use io::build_html_export_flags;
pub use pipeline::{PipelineEffect, PipelineEvent, PipelinePlan, PipelineStage, run, step_pipeline};
pub use rune_preview::bundle::{
    InteractiveInput, NamedBytes, PreviewBuildInput, RenderedBundle, ViewportInput, build_bundle,
    load_manifest, parse_action_script_json, verify_bundle_assets, write_bundle,
};
pub use rune_preview::diff::split_exported_html;
pub use rune_preview::fs_safe::ByteBudget;
pub use rune_preview::manifest::{
    ActionStep, AssetRole, FORMAT_ID, GitMetadata, HandoffMeasurement, MAX_ASSETS,
    MAX_MANIFEST_BYTES, MAX_SINGLE_ASSET_BYTES, MAX_TOTAL_BUNDLE_BYTES, MAX_VIEWPORTS,
    PreviewManifest, PreviewTheme, ScenarioMetadata, is_safe_relative_asset_path, sanitize_slug,
};
pub use rune_preview::mode::{
    BrowserCapabilities, FallbackReason, PreviewEffect, PreviewEvent, PreviewMode,
    check_interactive_capabilities, step_preview_mode,
};
pub use rune_preview::render::format_bytes;
pub use rune_preview::{
    assets, bundle, codec, diff, fs_safe, manifest, mode, render, sanitize, script_summary,
    validate,
};

const DEFAULT_WIDTH_PX: u32 = 1024;
const DEFAULT_HEIGHT_PX: u32 = 720;
const DEFAULT_SCALE: f32 = 2.0;
const DEFAULT_FONT_PACK: &str = "builtin-inter";
const DEFAULT_VIRTUAL_CLOCK: &str = "1970-01-01T00:00:00Z";

/// Formats a `{err_prefix}: {err}` failure off the hot path.
#[cold]
#[inline(never)]
fn prefixed_err(err_prefix: &str, err: &dyn std::fmt::Display) -> CliError {
    CliError::new(format!("{err_prefix}: {err}"))
}

fn write_json_pretty_stdout(value: &serde_json::Value, err_prefix: &str) -> Result<(), CliError> {
    let stdout = std::io::stdout();
    let mut writer = BufWriter::new(stdout.lock());
    serde_json::to_writer_pretty(&mut writer, value)
        .map_err(|e| prefixed_err(err_prefix, &e))?;
    writer
        .write_all(b"\n")
        .and_then(|()| writer.flush())
        .map_err(|e| prefixed_err(err_prefix, &e))
}

fn run_verify(bundle_dir: &Path, json_output: bool) -> Result<(), CliError> {
    let manifest = load_manifest(bundle_dir).map_err(CliError::new)?;
    verify_bundle_assets(bundle_dir, &manifest).map_err(CliError::new)?;
    if json_output {
        let payload = json!({
            "verified": true,
            "bundle_dir": bundle_dir.display().to_string(),
            "format": manifest.format,
            "schema_version": manifest.schema_version,
            "story": manifest.scenario.story,
            "viewport_widths": manifest.viewport_widths,
            "asset_count": manifest.assets.len(),
            "has_baseline": manifest.diff.has_baseline,
            "interactive_available": manifest.capabilities.interactive_available,
            "requires_jspi": manifest.capabilities.requires_jspi,
        });
        write_json_pretty_stdout(&payload, "failed to encode JSON output")?;
    } else {
        println!(
            "rune preview: verified {} (story {:?}, {} viewport(s), {} hashed asset(s))",
            bundle_dir.display(),
            manifest.scenario.story,
            manifest.viewports.len(),
            manifest.assets.len(),
        );
    }
    Ok(())
}

struct ValidatedInputs {
    story: String,
    title: String,
    fixture_id: String,
    font_pack_id: String,
    virtual_clock: String,
    widths: Vec<u32>,
    explicit_widths: bool,
    height_px: u32,
    scale: f32,
    theme: PreviewTheme,
    handoff_displacement: Option<f64>,
    out_dir: PathBuf,
}

fn validate_inputs(story: &str, args: &PreviewArgs) -> Result<ValidatedInputs, CliError> {
    let mut widths = args.widths.clone();
    let explicit_widths = !widths.is_empty();
    widths.sort_unstable();
    widths.dedup();
    if widths.len() > MAX_VIEWPORTS {
        return Err(usage_fmt(format_args!(
            "too many --width values ({}); maximum is {MAX_VIEWPORTS}",
            widths.len()
        )));
    }
    if widths.contains(&0) {
        return Err(CliError::usage("--width must be greater than 0"));
    }
    let height_px = args.height.unwrap_or(DEFAULT_HEIGHT_PX);
    if height_px == 0 {
        return Err(CliError::usage("--height must be greater than 0"));
    }
    let scale = match args.scale.as_deref() {
        Some(raw) => {
            let parsed = raw
                .parse::<f32>()
                .map_err(|_| usage_fmt(format_args!("invalid --scale '{raw}'")))?;
            if !(parsed.is_finite() && parsed > 0.0 && parsed <= 16.0) {
                return Err(usage_fmt(format_args!(
                    "invalid --scale '{raw}'; expected finite number in (0, 16]"
                )));
            }
            parsed
        }
        None => DEFAULT_SCALE,
    };
    let theme = match args.theme.as_deref() {
        Some(raw) => PreviewTheme::parse(raw).map_err(CliError::usage)?,
        None => PreviewTheme::Dark,
    };
    let handoff_displacement = match args.handoff_displacement.as_deref() {
        Some(raw) => {
            let parsed = raw
                .parse::<f64>()
                .map_err(|_| usage_fmt(format_args!("invalid --handoff-displacement '{raw}'")))?;
            if !(parsed.is_finite() && parsed >= 0.0) {
                return Err(usage_fmt(format_args!(
                    "invalid --handoff-displacement '{raw}'; expected finite number >= 0"
                )));
            }
            Some(parsed)
        }
        None => None,
    };
    let slug = sanitize_slug(story);
    let out_dir = args
        .out
        .clone()
        .unwrap_or_else(|| PathBuf::from("target").join("rune-preview").join(&slug));
    let title = trimmed_or(args.title.as_deref(), story);
    let fixture_id = trimmed_or(args.fixture.as_deref(), &slug);
    let font_pack_id = trimmed_or(args.font_pack.as_deref(), DEFAULT_FONT_PACK);
    let virtual_clock = trimmed_or(args.clock.as_deref(), DEFAULT_VIRTUAL_CLOCK);

    if args.head.is_none()
        && args.variant.is_some()
        && (args.app_bin.is_some() || args.manifest_path.is_some())
    {
        return Err(CliError::usage(
            "live `--html` capture exports named scenes (`--scene`) and does not apply `--variant`; pass pre-captured files via `--head <dir>` when comparing a playground variant",
        ));
    }

    Ok(ValidatedInputs {
        story: story.to_owned(),
        title,
        fixture_id,
        font_pack_id,
        virtual_clock,
        widths,
        explicit_widths,
        height_px,
        scale,
        theme,
        handoff_displacement,
        out_dir,
    })
}

/// Trims `value`, falling back to `default` when it is absent or blank.
fn trimmed_or(value: Option<&str>, default: &str) -> String {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
        .to_owned()
}

fn assemble_bundle(
    validated: &ValidatedInputs,
    args: &PreviewArgs,
    head: LoadedSide,
    baseline: Option<LoadedSide>,
    actions: Vec<ActionStep>,
    interactive: Option<InteractiveInput>,
) -> Result<RenderedBundle, CliError> {
    let head_rev = args.head_rev.clone().or_else(|| {
        if args.no_git {
            None
        } else {
            head.inherited_rev.clone().or_else(|| {
                std::env::current_dir()
                    .ok()
                    .and_then(|cwd| git_rev::git_head_rev(&cwd))
            })
        }
    });
    let base_rev = args
        .base_rev
        .clone()
        .or_else(|| baseline.as_ref().and_then(|b| b.inherited_rev.clone()));
    let base_ref = args
        .base_ref
        .clone()
        .or_else(|| baseline.as_ref().and_then(|b| b.inherited_ref.clone()));
    let head_ref = args.head_ref.clone().or(head.inherited_ref);
    let mut notes = Vec::new();
    if head.live_html_capture && !actions.is_empty() {
        notes.push(
            "Action script attached as declared metadata only; live `--html` capture exports the settled initial scene without executing `--script` steps.".to_owned(),
        );
    }
    if head.live_html_capture {
        notes.push(
            "Fixture ID, font pack ID, seed, and virtual clock are recorded as declared scenario metadata; `--html` does not override app fonts, RNG seed, or clock automatically.".to_owned(),
        );
    }
    if let Some(base) = baseline.as_ref()
        && !base.missing_widths.is_empty()
    {
        notes.push(format!(
            "Baseline preview bundle omitted requested viewport width(s) {:?}; those widths are shown head-only.",
            base.missing_widths
        ));
    }

    let mut base_map = baseline.map(|b| b.viewports).unwrap_or_default();
    let mut viewports = Vec::with_capacity(head.viewports.len());
    let mut handoff = Vec::with_capacity(head.viewports.len());
    for (width_px, hv) in head.viewports {
        let bv = base_map.remove(&width_px);
        let (baseline_html, baseline_css, baseline_nodes, baseline_still) = match bv {
            Some(b) => (Some(b.html), Some(b.css), b.nodes, b.still),
            None => (None, None, None, None),
        };
        if let Some(disp) = validated.handoff_displacement {
            handoff.push(HandoffMeasurement {
                viewport_width_px: width_px,
                font_pack_id: validated.font_pack_id.clone(),
                visual_displacement_px: Some(disp),
                browser_cls: None,
                first_present_ms: None,
                note: "Caller-supplied visual handoff displacement for this declared story, viewport, and font pack; browser CLS not measured separately.".to_owned(),
            });
        }
        viewports.push(ViewportInput {
            width_px,
            height_px: hv.height_px,
            head_html: hv.html,
            head_css: hv.css,
            head_nodes: hv.nodes,
            head_still: hv.still,
            baseline_html,
            baseline_css,
            baseline_nodes,
            baseline_still,
            omitted_input_nodes: hv.omitted_input_nodes,
            omitted_secure_nodes: hv.omitted_secure_nodes,
        });
    }

    let input = PreviewBuildInput {
        scenario: ScenarioMetadata {
            story: validated.story.clone(),
            title: validated.title.clone(),
            variant: args.variant.clone(),
            fixture_id: validated.fixture_id.clone(),
            font_pack_id: validated.font_pack_id.clone(),
            seed: args.seed,
            virtual_clock: validated.virtual_clock.clone(),
            theme: validated.theme,
            scale: validated.scale,
            height_px: validated.height_px,
            git: GitMetadata {
                baseline_rev: base_rev,
                head_rev,
                baseline_ref: base_ref,
                head_ref,
            },
        },
        viewports,
        actions,
        handoff,
        extra_assets: Vec::new(),
        interactive,
        notes,
    };
    build_bundle(input).map_err(CliError::new)
}

fn print_build_summary(
    out_dir: &Path,
    manifest: &PreviewManifest,
    json_output: bool,
) -> Result<(), CliError> {
    if json_output {
        let payload = json!({
            "out_dir": out_dir.display().to_string(),
            "index": out_dir.join("index.html").display().to_string(),
            "manifest": out_dir.join("manifest.json").display().to_string(),
            "story": manifest.scenario.story,
            "viewport_widths": manifest.viewport_widths,
            "has_baseline": manifest.diff.has_baseline,
            "changed_viewports": manifest.diff.changed_viewports,
            "identical_viewports": manifest.diff.identical_viewports,
            "static_transfer_bytes": manifest.diff.static_transfer_bytes,
            "interactive_transfer_bytes": manifest.diff.interactive_transfer_bytes,
            "reused_asset_count": manifest.diff.reused_asset_count,
            "reused_asset_bytes": manifest.diff.reused_asset_bytes,
            "interactive_available": manifest.capabilities.interactive_available,
            "requires_jspi": manifest.capabilities.requires_jspi,
            "oversized_interactive_warning": manifest.interactive.as_ref().is_some_and(|s| s.oversized_warning),
            "asset_count": manifest.assets.len(),
        });
        write_json_pretty_stdout(&payload, "failed to encode JSON summary")?;
        return Ok(());
    }

    let diff_desc = if manifest.diff.has_baseline {
        format!(
            "{} changed / {} identical",
            manifest.diff.changed_viewports, manifest.diff.identical_viewports
        )
    } else {
        "head-only (no baseline)".to_owned()
    };
    let inter_desc = match &manifest.interactive {
        Some(spec) => {
            let jspi = if spec.requires_jspi {
                ", requires JSPI"
            } else {
                ""
            };
            let warn = if spec.oversized_warning {
                " [warning: > 2 MiB]"
            } else {
                ""
            };
            format!("on-demand {}{jspi}{warn}", format_bytes(spec.total_bytes))
        }
        None => "static-only".to_owned(),
    };
    println!(
        "rune preview: wrote {} (story {:?}, widths {:?}, {diff_desc}, static {}, deduplicated {}, interactive: {})",
        out_dir.display(),
        manifest.scenario.story,
        manifest.viewport_widths,
        format_bytes(manifest.diff.static_transfer_bytes),
        format_bytes(manifest.diff.reused_asset_bytes),
        inter_desc,
    );
    Ok(())
}

#[cfg(test)]
mod tests;
