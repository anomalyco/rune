//! Web (`wasm32`) printing via hidden `<iframe>` and `window.print()`.
//!
//! Pure ` @page ` CSS and HTML document builders live outside `#[cfg(target_arch = "wasm32")]`
//! so they compile and run in unit tests on every platform.

use super::PrintOptions;

/// Generates a ` @page ` + print-layout stylesheet honoring `options`'s paper size,
/// orientation, and clamped margins.
pub(super) fn build_page_css(options: &PrintOptions) -> String {
    let (w, h) = options.effective_page_points();
    let m = options.page_margins().clamped(w, h);
    format!(
        "@page {{ size: {:.2}pt {:.2}pt; margin: {:.2}pt {:.2}pt {:.2}pt {:.2}pt; }}\n\
         html, body {{ margin: 0; padding: 0; background: #fff; }}\n\
         .rune-print-page {{ width: 100%; height: 100vh; display: flex; align-items: center; justify-content: center; page-break-after: always; break-after: page; }}\n\
         .rune-print-page:last-child {{ page-break-after: auto; break-after: auto; }}\n\
         .rune-print-page img {{ max-width: 100%; max-height: 100%; object-fit: contain; display: block; }}",
        w,
        h,
        m.top_pt(),
        m.right_pt(),
        m.bottom_pt(),
        m.left_pt(),
    )
}

/// Escapes special HTML characters in text content (for example `<title>`).
pub(super) fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Wraps an HTML document or fragment with Rune's ` @page ` stylesheet and document title.
pub(super) fn build_html_document(html: &str, options: &PrintOptions) -> String {
    let css = build_page_css(options);
    let style_tag = format!("<style data-rune-print>{css}</style>");
    let lower = html.to_ascii_lowercase();
    if let Some(pos) = lower.find("</head>") {
        let mut out = String::with_capacity(html.len() + style_tag.len());
        out.push_str(&html[..pos]);
        out.push_str(&style_tag);
        out.push_str(&html[pos..]);
        out
    } else if lower.contains("<html") {
        format!("{style_tag}{html}")
    } else {
        let title = escape_html(options.job_name_str());
        format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title>{style_tag}</head><body>{html}</body></html>"
        )
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) mod live {
    use super::{build_html_document, build_page_css, escape_html};
    use crate::platform::web::platform as js;
    use crate::print::{PreparedSource, PrintError, PrintOptions, PrintOutcome, PrintResult};

    pub(in super::super) fn is_supported() -> bool {
        web_sys::window().is_some()
    }

    pub(in super::super) fn print(source: PreparedSource<'_>, options: &PrintOptions) -> PrintResult {
        if !is_supported() {
            return Ok(PrintOutcome::Unsupported);
        }

        let res = match source {
            PreparedSource::Pdf(bytes) => js::print_pdf(bytes, options.job_name_str()),
            PreparedSource::Html(html) => {
                let doc = build_html_document(html, options);
                js::print_html(&doc)
            }
            PreparedSource::Pages(pages) => {
                let dims = js_sys::Uint32Array::new_with_length((pages.len() * 2) as u32);
                let buffers = js_sys::Array::new();
                for (i, page) in pages.iter().enumerate() {
                    dims.set_index((i * 2) as u32, page.width());
                    dims.set_index((i * 2 + 1) as u32, page.height());
                    buffers.push(&js_sys::Uint8Array::from(page.rgba()));
                }
                let css = build_page_css(options);
                let title = escape_html(options.job_name_str());
                js::print_rgba_pages(&dims, &buffers, &css, &title)
            }
        };

        match res {
            Ok(true) => Ok(PrintOutcome::Submitted),
            Ok(false) => Ok(PrintOutcome::Unsupported),
            Err(err) => Err(PrintError::Failed(
                err.as_string().unwrap_or_else(|| "browser print failed".to_owned()),
            )),
        }
    }
}
