#![forbid(unsafe_code)]

//! The static comparison shell of `index.html`: view and viewport radios, one panel of
//! sandboxed frames per viewport, and the static diff statistics table.

use std::fmt::Write;

use super::{escape_html, format_bytes, format_signed, push_chip};
use crate::manifest::{PreviewManifest, ViewportAssets, ViewportDiffStats};

pub(super) fn render_compare_shell(out: &mut String, manifest: &PreviewManifest, has_baseline: bool) {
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
        writeln!(
            out,
            "<input class=\"vp-radio\" type=\"radio\" name=\"rune-vp\" id=\"vp-{idx}\">"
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
        writeln!(
            out,
            "<label class=\"tab-btn\" for=\"vp-{idx}\">{}px</label>",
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
                // `format_signed`'s sign inlined, so one buffer instead of two.
                &format!(
                    "{} ({}{})",
                    d.head_nodes,
                    if d.node_delta > 0 { "+" } else { "" },
                    d.node_delta
                ),
            );
            // Append the unit to `format_signed`'s own buffer instead of formatting a second one.
            let mut html = format_signed(d.html_byte_delta);
            html.push_str(" B");
            push_chip(out, "html Δ", &html);
            let mut css = format_signed(d.css_byte_delta);
            css.push_str(" B");
            push_chip(out, "css Δ", &css);
        } else {
            push_chip(out, "nodes", &vp.head_nodes.to_string());
            push_chip(out, "html", &format_bytes(d.head_html_bytes));
            push_chip(out, "css", &format_bytes(d.head_css_bytes));
        }
    }
    if vp.omitted_input_nodes > 0 || vp.omitted_secure_nodes > 0 {
        writeln!(
            out,
            "<span class=\"chip chip-wn\">omitted inputs: {}, secure: {}</span>",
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
    // Snapshot HTML frames are never linked as top-level same-origin navigable pages; they render
    // strictly inside `<iframe sandbox="" referrerpolicy="no-referrer">`.
    write!(
        out,
        "<figure class=\"frame-card {class_name}\">\n<figcaption><span>{label} · {width_px}px</span><span>isolated · sandbox=&quot;&quot; · data: URLs stripped</span></figcaption>\n<div class=\"frame-scroll\">\n<iframe sandbox=\"\" referrerpolicy=\"no-referrer\" loading=\"lazy\" width=\"{width_px}\" height=\"{height_px}\" src=\"{escaped_path}\" title=\"{iframe_title}\"></iframe>\n",
    )
    .ok();
    if let Some(still) = still_path {
        let escaped_still = escape_html(still);
        let alt = escape_html(&format!(
            "{label} rendered still for {story} at {width_px}px"
        ));
        writeln!(
            out,
            "<img class=\"still-img\" src=\"{escaped_still}\" alt=\"{alt}\" loading=\"lazy\" decoding=\"async\">"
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
        writeln!(
            out,
            "<tr><td class=\"mono\">{}px</td><td class=\"mono\">{status}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{} B</td><td class=\"num\">{} B</td><td class=\"num\">+{} / -{}</td><td class=\"num\">+{} / -{}</td></tr>",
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
                writeln!(out, "<li class=\"{cls}\">{}</li>", escape_html(sample)).ok();
            }
            out.push_str("</ul>\n");
        }
    }
    out.push_str("</div>\n</details>\n");
}
