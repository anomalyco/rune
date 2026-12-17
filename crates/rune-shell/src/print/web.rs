//! Web (`wasm32`) printing via hidden `<iframe>` and `window.print()`.
//!
//! Pure ` @page ` CSS and HTML document builders live outside `#[cfg(target_arch = "wasm32")]`
//! so they compile and run in unit tests on every platform.

use super::PrintOptions;

/// Generates a ` @page ` + print-layout stylesheet honoring `options`'s paper size,
/// orientation, and clamped margins.
#[doc(hidden)] pub fn build_page_css(options: &PrintOptions) -> String {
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
#[doc(hidden)] pub fn escape_html(text: &str) -> String {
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

/// Byte offset of the first ASCII case-insensitive match of `needle` (lowercase ASCII) in
/// `hay`, without lowercasing a copy of `hay`. Same offsets as searching
/// `hay.to_ascii_lowercase()`, which changes only ASCII bytes; a match starts at an ASCII byte,
/// so the offset is a char boundary.
fn find_ascii_ci(hay: &str, needle: &[u8]) -> Option<usize> {
    hay.as_bytes().windows(needle.len()).position(|w| w.eq_ignore_ascii_case(needle))
}

/// Wraps an HTML document or fragment with Rune's ` @page ` stylesheet and document title.
#[doc(hidden)] pub fn build_html_document(html: &str, options: &PrintOptions) -> String {
    let css = build_page_css(options);
    let style_tag = ["<style data-rune-print>", css.as_str(), "</style>"].concat();
    if let Some(pos) = find_ascii_ci(html, b"</head>") {
        [&html[..pos], style_tag.as_str(), &html[pos..]].concat()
    } else if find_ascii_ci(html, b"<html").is_some() {
        [style_tag.as_str(), html].concat()
    } else {
        let title = escape_html(options.job_name_str());
        [
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>",
            title.as_str(),
            "</title>",
            style_tag.as_str(),
            "</head><body>",
            html,
            "</body></html>",
        ]
        .concat()
    }
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub mod live {
    use super::{build_html_document, build_page_css, escape_html};
    use rune_host::platform::target_hooks;
    use crate::print::{PreparedSource, PrintError, PrintOptions, PrintOutcome, PrintResult};

    #[doc(hidden)] pub fn is_supported() -> bool {
        web_sys::window().is_some()
    }

    #[doc(hidden)] pub fn print(source: PreparedSource<'_>, options: &PrintOptions) -> PrintResult {
        if !is_supported() {
            return Ok(PrintOutcome::Unsupported);
        }

        let res = match source {
            PreparedSource::Pdf(bytes) => target_hooks::web_print_pdf(bytes, options.job_name_str()),
            PreparedSource::Html(html) => {
                let doc = build_html_document(html, options);
                target_hooks::web_print_html(&doc)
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
                target_hooks::web_print_rgba_pages(&dims, &buffers, &css, &title)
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
