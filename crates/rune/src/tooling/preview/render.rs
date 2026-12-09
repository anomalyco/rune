#![forbid(unsafe_code)]

//! Pure static-first HTML, CSS, security policy, and on-demand interactive loader rendering for
//! fixture-backed story preview bundles.
//!
//! Every user-supplied string is escaped via [`escape_html`]. The generated `index.html` contains
//! zero inline `<style>` or inline `<script>` tags so strict CSP (`style-src 'self'`,
//! `script-src 'self' 'wasm-unsafe-eval'` only when interactive is attached) works without
//! `'unsafe-inline'`.

use std::fmt::Write;

use super::diff::strip_script_tags;
use super::manifest::{
    ActionStep, AssetRole, HashedAsset, InteractiveSpec, JSPI_MIN_BROWSERS, PreviewManifest,
    SecurityPolicy, ViewportAssets, ViewportDiffStats,
};

/// Escapes HTML text and attribute values strictly (including single quotes) and drops NUL bytes.
pub fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\0' => {}
            other => out.push(other),
        }
    }
    out
}

/// Formats byte counts compactly with binary units (`B`, `KiB`, `MiB`).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / KIB)
    } else {
        format!("{:.2} MiB", bytes as f64 / MIB)
    }
}

/// Formats a signed delta with an explicit leading `+` or `-` (or `0`).
pub fn format_signed(delta: i64) -> String {
    if delta > 0 {
        format!("+{delta}")
    } else {
        format!("{delta}")
    }
}

/// Builds strict CSP, sandbox, referrer, and isolation metadata for a preview bundle.
pub fn build_security_policy(has_interactive: bool) -> SecurityPolicy {
    let frame_csp =
        "default-src 'none'; style-src 'self'; img-src 'self'; font-src 'self'; base-uri 'none'; form-action 'none'"
            .to_owned();
    let meta_csp = if has_interactive {
        "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self'; font-src 'self'; frame-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'"
            .to_owned()
    } else {
        "default-src 'none'; style-src 'self'; img-src 'self'; font-src 'self'; frame-src 'self'; base-uri 'none'; form-action 'none'"
            .to_owned()
    };
    let header_csp = format!("{meta_csp}; frame-ancestors 'none'");
    let recommended_headers = vec![
        ("Content-Security-Policy".to_owned(), header_csp),
        ("Referrer-Policy".to_owned(), "no-referrer".to_owned()),
        ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
        (
            "Cross-Origin-Opener-Policy".to_owned(),
            "same-origin".to_owned(),
        ),
        (
            "Cross-Origin-Resource-Policy".to_owned(),
            "same-origin".to_owned(),
        ),
        (
            "Permissions-Policy".to_owned(),
            "camera=(), microphone=(), geolocation=()".to_owned(),
        ),
        (
            "Cache-Control (assets/*)".to_owned(),
            "public, max-age=31536000, immutable".to_owned(),
        ),
        (
            "Cache-Control (index.html, manifest.json)".to_owned(),
            "no-cache".to_owned(),
        ),
    ];
    SecurityPolicy {
        meta_csp,
        frame_csp,
        iframe_sandbox: String::new(),
        referrer_policy: "no-referrer".to_owned(),
        recommended_headers,
        origin_isolation_note: "Host shared PR preview bundles on a dedicated sandbox origin separate from application cookies, storage, and API credentials. Static snapshots render inside opaque sandboxed iframes (sandbox=\"\") with scripts and network requests blocked.".to_owned(),
    }
}

/// Renders one isolated static viewport document stored under `assets/`.
///
/// The title is intentionally side-neutral (story + width only) so identical baseline and head
/// viewports hash to the exact same `blake3` digest and reuse one cached asset across PRs.
pub fn render_snapshot_frame_html(
    story: &str,
    width_px: u32,
    css_filename: &str,
    body_html: &str,
    frame_csp: &str,
) -> String {
    let safe_body = strip_script_tags(body_html);
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width={width_px},initial-scale=1\">\n<meta name=\"referrer\" content=\"no-referrer\">\n<meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">\n<title>{title} ({width_px}px)</title>\n<link rel=\"stylesheet\" href=\"{css}\">\n</head>\n<body>\n{safe_body}\n</body>\n</html>\n",
        csp = escape_html(frame_csp),
        title = escape_html(story),
        css = escape_html(css_filename),
    )
}

pub use super::assets::{render_chrome_css, render_interactive_loader_js};

/// Renders the self-contained, static-first `index.html` review page for `manifest`.
pub fn render_index_html(manifest: &PreviewManifest) -> String {
    let sc = &manifest.scenario;
    let has_baseline = manifest.diff.has_baseline;
    let mut out = String::with_capacity(8192);

    write!(
        out,
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n<meta name=\"referrer\" content=\"{referrer}\">\n<meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">\n<title>{title} — Rune Story Preview</title>\n<link rel=\"stylesheet\" href=\"{chrome_css}\">\n</head>\n<body>\n<main class=\"page\">\n",
        referrer = escape_html(&manifest.security.referrer_policy),
        csp = escape_html(&manifest.security.meta_csp),
        title = escape_html(&sc.title),
        chrome_css = escape_html(&manifest.chrome_css),
    )
    .ok();

    render_header(&mut out, manifest);

    out.push_str(
        "<noscript><div class=\"notice notice-ok\"><strong>JavaScript disabled:</strong> showing the full static comparison, viewport selector, diff statistics, and scripted action trace without JavaScript. On-demand interactive activation requires JavaScript and browser capability checks.</div></noscript>\n",
    );

    render_kpis(&mut out, manifest);
    render_interactive_card(&mut out, manifest);
    render_compare_shell(&mut out, manifest, has_baseline);
    render_actions_panel(&mut out, &manifest.actions);
    render_handoff_panel(&mut out, manifest);
    render_assets_panel(&mut out, &manifest.assets);
    render_security_panel(&mut out, manifest);

    write!(
        out,
        "<footer class=\"ftr\"><span>Rune preview bundle · schema v{ver} · single-window static-first review · no server or live credentials required</span><a href=\"manifest.json\" rel=\"noopener noreferrer\">manifest.json</a></footer>\n</main>\n",
        ver = manifest.schema_version,
    )
    .ok();

    if let Some(spec) = &manifest.interactive {
        write!(
            out,
            "<script defer src=\"{}\"></script>\n",
            escape_html(&spec.loader_js)
        )
        .ok();
    }
    out.push_str("</body>\n</html>\n");
    out
}

fn render_header(out: &mut String, manifest: &PreviewManifest) {
    let sc = &manifest.scenario;
    out.push_str("<header class=\"hdr\">\n");
    write!(
        out,
        "<p class=\"eyebrow\">Rune Story Preview · {story}</p>\n<h1>{title}</h1>\n<div class=\"chips\">\n",
        story = escape_html(&sc.story),
        title = escape_html(&sc.title),
    )
    .ok();
    if let Some(variant) = sc.variant.as_deref() {
        push_chip(out, "variant", variant);
    }
    push_chip(out, "fixture", &sc.fixture_id);
    push_chip(out, "font", &sc.font_pack_id);
    push_chip(out, "seed", &sc.seed.to_string());
    push_chip(out, "clock", &sc.virtual_clock);
    push_chip(out, "theme", sc.theme.as_str());
    push_chip(out, "scale", &format!("{:.2}x", sc.scale));
    if let Some(rev) = sc.git.baseline_rev.as_deref() {
        let label = sc.git.baseline_ref.as_deref().unwrap_or("baseline");
        push_chip(out, label, short_rev(rev));
    } else if let Some(r) = sc.git.baseline_ref.as_deref() {
        push_chip(out, "baseline", r);
    }
    if let Some(rev) = sc.git.head_rev.as_deref() {
        let label = sc.git.head_ref.as_deref().unwrap_or("head");
        push_chip(out, label, short_rev(rev));
    } else if let Some(r) = sc.git.head_ref.as_deref() {
        push_chip(out, "head", r);
    }
    out.push_str("<span class=\"chip chip-ok\">offline · no credentials</span>\n");
    out.push_str("</div>\n</header>\n");
}

fn push_chip(out: &mut String, label: &str, value: &str) {
    write!(
        out,
        "<span class=\"chip\"><strong>{}:</strong> {}</span>\n",
        escape_html(label),
        escape_html(value),
    )
    .ok();
}

fn short_rev(rev: &str) -> &str {
    if rev.len() > 12 && rev.is_ascii() {
        &rev[..12]
    } else {
        rev
    }
}

fn render_kpis(out: &mut String, manifest: &PreviewManifest) {
    let diff = &manifest.diff;
    let widths_list = manifest
        .viewport_widths
        .iter()
        .map(|w| format!("{w}px"))
        .collect::<Vec<_>>()
        .join(", ");
    let diff_headline = if diff.has_baseline {
        format!(
            "{} changed / {} identical",
            diff.changed_viewports, diff.identical_viewports
        )
    } else {
        "Head only".to_owned()
    };
    let diff_sub = if diff.has_baseline {
        "baseline vs head viewports".to_owned()
    } else {
        "no baseline attached".to_owned()
    };
    let interactive_headline = match &manifest.interactive {
        Some(spec) => format_bytes(spec.total_bytes),
        None => "Static only".to_owned(),
    };
    let interactive_sub = match &manifest.interactive {
        Some(spec) if spec.requires_jspi => "on-demand · requires JSPI",
        Some(_) => "on-demand · click to load",
        None => "no WASM attached",
    };

    out.push_str("<section class=\"kpis\" aria-label=\"Bundle summary\">\n");
    push_kpi(
        out,
        "Viewports",
        &manifest.viewports.len().to_string(),
        &widths_list,
    );
    push_kpi(out, "Comparison", &diff_headline, &diff_sub);
    push_kpi(
        out,
        "Static assets",
        &format_bytes(diff.static_transfer_bytes),
        "hashed & cacheable across PRs",
    );
    push_kpi(
        out,
        "Deduplicated",
        &format_bytes(diff.reused_asset_bytes),
        &format!("{} shared asset ref(s)", diff.reused_asset_count),
    );
    push_kpi(
        out,
        "Interactive WASM",
        &interactive_headline,
        interactive_sub,
    );
    out.push_str("</section>\n");
}

fn push_kpi(out: &mut String, label: &str, value: &str, sub: &str) {
    write!(
        out,
        "<div class=\"kpi\"><div class=\"kpi-lbl\">{}</div><div class=\"kpi-val\">{}</div><div class=\"kpi-sub\">{}</div></div>\n",
        escape_html(label),
        escape_html(value),
        escape_html(sub),
    )
    .ok();
}

fn render_interactive_card(out: &mut String, manifest: &PreviewManifest) {
    match &manifest.interactive {
        None => {
            out.push_str(
                "<section class=\"interactive-card\" id=\"rune-interactive\" data-state=\"static-only\">\n\
<div class=\"interactive-row\">\n\
<div><strong>Static-first comparison bundle</strong><p class=\"interactive-status\">No standalone interactive story WASM artifact is attached. Pass <code>--interactive &lt;wasm-dir&gt;</code> to enable opt-in reviewer activation while keeping the initial download static.</p></div>\n\
<span class=\"chip\">no JS required</span>\n\
</div>\n\
</section>\n",
            );
        }
        Some(spec) => render_interactive_spec_card(out, manifest, spec),
    }
}

fn render_interactive_spec_card(
    out: &mut String,
    manifest: &PreviewManifest,
    spec: &InteractiveSpec,
) {
    let sc = &manifest.scenario;
    write!(
        out,
        "<section class=\"interactive-card\" id=\"rune-interactive\" data-state=\"awaiting-probe\" data-entry=\"{entry}\" data-wasm=\"{wasm}\" data-bytes=\"{bytes}\" data-requires-jspi=\"{jspi}\" data-requires-webgpu=\"{webgpu}\" data-supports-webgl2=\"{webgl2}\" data-story=\"{story}\" data-seed=\"{seed}\" data-clock=\"{clock}\" data-mount-id=\"{mount}\">\n",
        entry = escape_html(&spec.entry_js),
        wasm = escape_html(&spec.wasm_asset),
        bytes = spec.total_bytes,
        jspi = spec.requires_jspi,
        webgpu = spec.requires_webgpu,
        webgl2 = spec.supports_webgl2,
        story = escape_html(&sc.story),
        seed = sc.seed,
        clock = escape_html(&sc.virtual_clock),
        mount = escape_html(&spec.mount_id),
    )
    .ok();

    out.push_str("<div class=\"interactive-row\">\n<div class=\"chips\">\n");
    out.push_str("<span class=\"chip\"><strong>mode:</strong> on-demand only</span>\n");
    push_chip(out, "payload", &format_bytes(spec.total_bytes));
    if spec.requires_jspi {
        out.push_str("<span class=\"chip chip-wn\">requires JSPI</span>\n");
    } else {
        out.push_str("<span class=\"chip chip-ok\">non-JSPI entry</span>\n");
    }
    if spec.requires_webgpu && !spec.supports_webgl2 {
        out.push_str("<span class=\"chip\">WebGPU</span>\n");
    } else {
        out.push_str("<span class=\"chip\">WebGPU / WebGL2</span>\n");
    }
    if spec.oversized_warning {
        out.push_str("<span class=\"chip chip-wn\">oversized (&gt; 2 MiB)</span>\n");
    }
    out.push_str("</div>\n<div>\n");
    write!(
        out,
        "<button type=\"button\" class=\"btn\" id=\"rune-try-interactive\" disabled>Try interactive ({})</button>\n",
        escape_html(&format_bytes(spec.total_bytes)),
    )
    .ok();
    out.push_str(
        "<button type=\"button\" class=\"btn btn-sec\" id=\"rune-back-static\" hidden>Back to static</button>\n",
    );
    out.push_str("</div>\n</div>\n");

    let default_status = if spec.requires_jspi {
        format!(
            "Nothing downloads until you click Try interactive. Requires JavaScript, HTTP(S) origin, WebAssembly.Suspending / WebAssembly.promising ({JSPI_MIN_BROWSERS}), and GPU support. Older or non-JSPI browsers retain the static before/after comparison and recorded action trace below."
        )
    } else {
        "Nothing downloads until you click Try interactive. Requires JavaScript, HTTP(S) origin, and WebAssembly + WebGPU/WebGL2. Unsupported browsers retain the static before/after comparison and recorded action trace below.".to_owned()
    };
    write!(
        out,
        "<p class=\"interactive-status\" id=\"rune-interactive-status\" role=\"status\">{}</p>\n",
        escape_html(&default_status),
    )
    .ok();
    if spec.oversized_warning {
        out.push_str("<p class=\"notice notice-wn\"><strong>Size notice:</strong> This interactive payload exceeds 2 MiB. Consider building a standalone single-story entry instead of bundling a full application module.</p>\n");
    }
    write!(
        out,
        "<div class=\"interactive-stage\" id=\"{}\" hidden></div>\n</section>\n",
        escape_html(&spec.mount_id),
    )
    .ok();
}

fn render_compare_shell(out: &mut String, manifest: &PreviewManifest, has_baseline: bool) {
    out.push_str("<section class=\"compare-shell\" aria-label=\"Static story comparison\">\n");
    if has_baseline {
        out.push_str(
            "<input class=\"view-radio\" type=\"radio\" name=\"rune-view\" id=\"view-side\" checked>\n\
<input class=\"view-radio\" type=\"radio\" name=\"rune-view\" id=\"view-head\">\n\
<input class=\"view-radio\" type=\"radio\" name=\"rune-view\" id=\"view-base\">\n\
<input class=\"view-radio\" type=\"radio\" name=\"rune-view\" id=\"view-diff\">\n",
        );
    } else {
        out.push_str(
            "<input class=\"view-radio\" type=\"radio\" name=\"rune-view\" id=\"view-head\" checked>\n\
<input class=\"view-radio\" type=\"radio\" name=\"rune-view\" id=\"view-diff\">\n",
        );
    }

    out.push_str(
        "<input class=\"vp-radio\" type=\"radio\" name=\"rune-vp\" id=\"vp-all\" checked>\n",
    );
    for idx in 0..manifest.viewports.len() {
        write!(
            out,
            "<input class=\"vp-radio\" type=\"radio\" name=\"rune-vp\" id=\"vp-{idx}\">\n"
        )
        .ok();
    }

    out.push_str("<div class=\"tab-bars\">\n<div class=\"tab-group\" role=\"group\" aria-label=\"Comparison view\">\n");
    if has_baseline {
        out.push_str("<label class=\"tab-btn\" for=\"view-side\">Side by side</label>\n");
        out.push_str("<label class=\"tab-btn\" for=\"view-head\">Head only</label>\n");
        out.push_str("<label class=\"tab-btn\" for=\"view-base\">Baseline only</label>\n");
    } else {
        out.push_str("<label class=\"tab-btn\" for=\"view-head\">Head preview</label>\n");
    }
    out.push_str("<label class=\"tab-btn\" for=\"view-diff\">Diff summary</label>\n</div>\n");

    out.push_str("<div class=\"tab-group\" role=\"group\" aria-label=\"Viewport width\">\n");
    out.push_str("<label class=\"tab-btn\" for=\"vp-all\">All widths</label>\n");
    for (idx, vp) in manifest.viewports.iter().enumerate() {
        write!(
            out,
            "<label class=\"tab-btn\" for=\"vp-{idx}\">{}px</label>\n",
            vp.width_px
        )
        .ok();
    }
    out.push_str("</div>\n</div>\n");

    out.push_str("<div class=\"viewports-wrap\">\n");
    for (idx, vp) in manifest.viewports.iter().enumerate() {
        let diff_stat = manifest
            .diff
            .viewports
            .iter()
            .find(|d| d.width_px == vp.width_px);
        render_viewport_panel(out, idx, vp, diff_stat, &manifest.scenario.story);
    }
    out.push_str("</div>\n");

    render_diff_panel(out, manifest);
    out.push_str("</section>\n");
}

fn render_viewport_panel(
    out: &mut String,
    idx: usize,
    vp: &ViewportAssets,
    diff: Option<&ViewportDiffStats>,
    story: &str,
) {
    write!(
        out,
        "<article class=\"vp-panel vp-panel-{idx}\">\n<div class=\"vp-head\">\n<h2>Viewport {w} &times; {h} px</h2>\n<div class=\"chips\">\n",
        w = vp.width_px,
        h = vp.height_px,
    )
    .ok();
    if let Some(d) = diff {
        if vp.baseline_html.is_some() {
            if d.html_identical && d.css_identical {
                out.push_str("<span class=\"chip chip-ok\">identical</span>\n");
            } else {
                out.push_str("<span class=\"chip chip-wn\">changed</span>\n");
            }
            push_chip(
                out,
                "nodes",
                &format!("{} ({})", d.head_nodes, format_signed(d.node_delta)),
            );
            push_chip(
                out,
                "html Δ",
                &format!("{} B", format_signed(d.html_byte_delta)),
            );
            push_chip(
                out,
                "css Δ",
                &format!("{} B", format_signed(d.css_byte_delta)),
            );
        } else {
            push_chip(out, "nodes", &vp.head_nodes.to_string());
            push_chip(out, "html", &format_bytes(d.head_html_bytes));
            push_chip(out, "css", &format_bytes(d.head_css_bytes));
        }
    }
    if vp.omitted_input_nodes > 0 || vp.omitted_secure_nodes > 0 {
        write!(
            out,
            "<span class=\"chip chip-wn\">omitted inputs: {}, secure: {}</span>\n",
            vp.omitted_input_nodes, vp.omitted_secure_nodes
        )
        .ok();
    }
    out.push_str("</div>\n</div>\n<div class=\"frames-grid\">\n");

    if let Some(base_html) = vp.baseline_html.as_deref() {
        render_frame_card(
            out,
            "frame-baseline",
            "Baseline",
            story,
            vp.width_px,
            vp.height_px,
            base_html,
            vp.baseline_still.as_deref(),
        );
    }
    render_frame_card(
        out,
        "frame-head",
        "Head",
        story,
        vp.width_px,
        vp.height_px,
        &vp.head_html,
        vp.head_still.as_deref(),
    );

    out.push_str("</div>\n</article>\n");
}

#[allow(clippy::too_many_arguments)]
fn render_frame_card(
    out: &mut String,
    class_name: &str,
    label: &str,
    story: &str,
    width_px: u32,
    height_px: u32,
    frame_path: &str,
    still_path: Option<&str>,
) {
    let escaped_path = escape_html(frame_path);
    let iframe_title = escape_html(&format!(
        "{label} static preview for {story} at {width_px}px"
    ));
    write!(
        out,
        "<figure class=\"frame-card {class_name}\">\n<figcaption><span>{label} · {width_px}px</span><a href=\"{escaped_path}\" rel=\"noopener noreferrer\">Open frame</a></figcaption>\n<div class=\"frame-scroll\">\n<iframe sandbox=\"\" referrerpolicy=\"no-referrer\" loading=\"lazy\" width=\"{width_px}\" height=\"{height_px}\" src=\"{escaped_path}\" title=\"{iframe_title}\"></iframe>\n",
    )
    .ok();
    if let Some(still) = still_path {
        let escaped_still = escape_html(still);
        let alt = escape_html(&format!(
            "{label} rendered still for {story} at {width_px}px"
        ));
        write!(
            out,
            "<img class=\"still-img\" src=\"{escaped_still}\" alt=\"{alt}\" loading=\"lazy\" decoding=\"async\">\n"
        )
        .ok();
    }
    out.push_str("</div>\n</figure>\n");
}

fn render_diff_panel(out: &mut String, manifest: &PreviewManifest) {
    out.push_str(
        "<details class=\"panel\" open>\n<summary><span>Static diff statistics</span><span class=\"mono\">",
    );
    if manifest.diff.has_baseline {
        write!(
            out,
            "{} changed · {} identical",
            manifest.diff.changed_viewports, manifest.diff.identical_viewports
        )
        .ok();
    } else {
        out.push_str("head only (no baseline)");
    }
    out.push_str("</span></summary>\n<div class=\"panel-body\">\n");
    out.push_str("<table>\n<thead><tr><th>Width</th><th>Status</th><th class=\"num\">Base nodes</th><th class=\"num\">Head nodes</th><th class=\"num\">Node Δ</th><th class=\"num\">HTML Δ</th><th class=\"num\">CSS Δ</th><th class=\"num\">Markup +/−</th><th class=\"num\">Text +/−</th></tr></thead>\n<tbody>\n");
    for d in &manifest.diff.viewports {
        let vp_has_base = manifest
            .viewports
            .iter()
            .find(|v| v.width_px == d.width_px)
            .is_some_and(|v| v.baseline_html.is_some());
        let status = if !vp_has_base {
            "head-only"
        } else if d.html_identical && d.css_identical {
            "identical"
        } else if d.html_identical {
            "css-changed"
        } else if d.css_identical {
            "html-changed"
        } else {
            "html+css-changed"
        };
        write!(
            out,
            "<tr><td class=\"mono\">{}px</td><td class=\"mono\">{status}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{} B</td><td class=\"num\">{} B</td><td class=\"num\">+{} / -{}</td><td class=\"num\">+{} / -{}</td></tr>\n",
            d.width_px,
            d.baseline_nodes,
            d.head_nodes,
            format_signed(d.node_delta),
            format_signed(d.html_byte_delta),
            format_signed(d.css_byte_delta),
            d.added_lines,
            d.removed_lines,
            d.text_added,
            d.text_removed,
        )
        .ok();
    }
    out.push_str("</tbody>\n</table>\n");

    let any_samples = manifest
        .diff
        .viewports
        .iter()
        .any(|d| !d.sample_changes.is_empty());
    if any_samples {
        for d in &manifest.diff.viewports {
            if d.sample_changes.is_empty() {
                continue;
            }
            write!(
                out,
                "<p class=\"note-text\">Sample text differences at <code>{}px</code>:</p>\n<ul class=\"samples\">\n",
                d.width_px
            )
            .ok();
            for sample in &d.sample_changes {
                let cls = if sample.starts_with("+ ") {
                    "sample-add"
                } else {
                    "sample-rem"
                };
                write!(out, "<li class=\"{cls}\">{}</li>\n", escape_html(sample)).ok();
            }
            out.push_str("</ul>\n");
        }
    }
    out.push_str("</div>\n</details>\n");
}

fn render_actions_panel(out: &mut String, actions: &[ActionStep]) {
    write!(
        out,
        "<details class=\"panel\" open>\n<summary><span>Scripted action sequence</span><span class=\"mono\">{} step(s)</span></summary>\n<div class=\"panel-body\">\n",
        actions.len()
    )
    .ok();
    if actions.is_empty() {
        out.push_str("<p class=\"note-text\">No scripted actions were recorded for this preview bundle (initial settled story state only). Pass <code>--script &lt;file.json&gt;</code> to record a shared action sequence.</p>\n");
    } else {
        out.push_str("<p class=\"note-text\">Identical deterministic action sequence declared for both baseline and head under the same fixture seed and virtual clock.</p>\n");
        out.push_str("<table>\n<thead><tr><th class=\"num\">#</th><th class=\"num\">t (s)</th><th>Action</th><th>Target</th><th>Detail</th></tr></thead>\n<tbody>\n");
        for step in actions {
            write!(
                out,
                "<tr><td class=\"num\">{}</td><td class=\"num\">{:.3}</td><td class=\"mono\">{}</td><td class=\"mono\">{}</td><td>{}</td></tr>\n",
                step.index + 1,
                step.t_secs,
                escape_html(&step.kind),
                escape_html(step.target.as_deref().unwrap_or("—")),
                escape_html(step.detail.as_deref().unwrap_or("—")),
            )
            .ok();
        }
        out.push_str("</tbody>\n</table>\n");
    }
    out.push_str("</div>\n</details>\n");
}

fn render_handoff_panel(out: &mut String, manifest: &PreviewManifest) {
    write!(
        out,
        "<details class=\"panel\">\n<summary><span>Handoff &amp; layout measurement contract</span><span class=\"mono\">{} slot(s)</span></summary>\n<div class=\"panel-body\">\n",
        manifest.handoff.len()
    )
    .ok();
    out.push_str("<p class=\"note-text\">Static HTML export performs a visual handoff when an interactive canvas mounts; it is not universal zero-CLS hydration. Measurements below apply strictly to the declared story, viewport width, and font pack. Visual handoff displacement is tracked separately from browser CLS because canvas contents can shift inside a stationary rectangle without reporting layout shift.</p>\n");
    out.push_str("<table>\n<thead><tr><th>Viewport</th><th>Font pack</th><th class=\"num\">Visual displacement</th><th class=\"num\">Browser CLS</th><th class=\"num\">First present</th><th>Note</th></tr></thead>\n<tbody>\n");
    for h in &manifest.handoff {
        let disp = format_opt_metric(h.visual_displacement_px, " px");
        let cls = format_opt_metric(h.browser_cls, "");
        let present = format_opt_metric(h.first_present_ms, " ms");
        write!(
            out,
            "<tr><td class=\"mono\">{}px</td><td class=\"mono\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td>{}</td></tr>\n",
            h.viewport_width_px,
            escape_html(&h.font_pack_id),
            escape_html(&disp),
            escape_html(&cls),
            escape_html(&present),
            escape_html(&h.note),
        )
        .ok();
    }
    out.push_str("</tbody>\n</table>\n");
    if !manifest.notes.is_empty() {
        out.push_str("<ul class=\"samples\">\n");
        for note in &manifest.notes {
            write!(out, "<li>{}</li>\n", escape_html(note)).ok();
        }
        out.push_str("</ul>\n");
    }
    out.push_str("</div>\n</details>\n");
}

fn format_opt_metric(value: Option<f64>, suffix: &str) -> String {
    match value {
        Some(v) => format!("{v:.2}{suffix}"),
        None => "unmeasured".to_owned(),
    }
}

fn render_assets_panel(out: &mut String, assets: &[HashedAsset]) {
    write!(
        out,
        "<details class=\"panel\">\n<summary><span>Content-addressed assets</span><span class=\"mono\">{} file(s)</span></summary>\n<div class=\"panel-body\">\n",
        assets.len()
    )
    .ok();
    out.push_str("<p class=\"note-text\">Assets are keyed by their <code>blake3</code> content digest under <code>assets/</code> rather than base64-inlined into <code>index.html</code>, allowing immutable caching and reuse across PRs.</p>\n");
    out.push_str("<table>\n<thead><tr><th>Path</th><th>Role</th><th>Delivery</th><th>Media type</th><th class=\"num\">Size</th><th>BLAKE3</th></tr></thead>\n<tbody>\n");
    for asset in assets {
        let delivery = if asset.role.is_on_demand_interactive() {
            "on-demand"
        } else if asset.role == AssetRole::InteractiveLoader {
            "deferred loader"
        } else {
            "static"
        };
        let short_hash = if asset.blake3.len() >= 16 && asset.blake3.is_ascii() {
            &asset.blake3[..16]
        } else {
            &asset.blake3
        };
        write!(
            out,
            "<tr><td class=\"mono\"><a href=\"{path}\" rel=\"noopener noreferrer\">{path}</a></td><td class=\"mono\">{role}</td><td class=\"mono\">{delivery}</td><td class=\"mono\">{mime}</td><td class=\"num\">{size}</td><td class=\"mono\" title=\"{full}\">{short}…</td></tr>\n",
            path = escape_html(&asset.path),
            role = escape_html(asset.role.as_str()),
            mime = escape_html(&asset.media_type),
            size = escape_html(&format_bytes(asset.bytes)),
            full = escape_html(&asset.blake3),
            short = escape_html(short_hash),
        )
        .ok();
    }
    out.push_str("</tbody>\n</table>\n</div>\n</details>\n");
}

fn render_security_panel(out: &mut String, manifest: &PreviewManifest) {
    let sec = &manifest.security;
    out.push_str("<details class=\"panel\">\n<summary><span>Security &amp; origin isolation</span><span class=\"mono\">sandbox=&quot;&quot; · no-referrer</span></summary>\n<div class=\"panel-body\">\n");
    write!(
        out,
        "<p class=\"note-text\">{}</p>\n",
        escape_html(&sec.origin_isolation_note)
    )
    .ok();
    out.push_str(
        "<table>\n<thead><tr><th>Control / Header</th><th>Value</th></tr></thead>\n<tbody>\n",
    );
    write!(
        out,
        "<tr><td class=\"mono\">meta CSP</td><td class=\"mono\">{}</td></tr>\n",
        escape_html(&sec.meta_csp)
    )
    .ok();
    write!(
        out,
        "<tr><td class=\"mono\">snapshot frame CSP</td><td class=\"mono\">{}</td></tr>\n",
        escape_html(&sec.frame_csp)
    )
    .ok();
    for (name, value) in &sec.recommended_headers {
        write!(
            out,
            "<tr><td class=\"mono\">{}</td><td class=\"mono\">{}</td></tr>\n",
            escape_html(name),
            escape_html(value),
        )
        .ok();
    }
    out.push_str("</tbody>\n</table>\n</div>\n</details>\n");
}
