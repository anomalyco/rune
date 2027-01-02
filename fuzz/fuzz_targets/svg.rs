#![no_main]

use std::time::Duration;

use libfuzzer_sys::fuzz_target;
use rune_svg::{
    CompileBudget, SvgOptions, compile_icon_plan, compile_svg, preflight_compiled_svg_dimensions,
    render_compiled_svg_pixmap, render_compiled_svg_pixmap_at,
};

fn fuzz_options() -> SvgOptions {
    let mut budget = CompileBudget::root();
    budget.max_bytes = 256 * 1024;
    budget.max_xml_depth = 64;
    budget.max_nodes = 2_048;
    budget.max_resource_refs = 256;
    budget.max_resource_depth = 16;
    budget.max_href_chain = 16;
    budget.max_tref_count = 32;
    budget.max_tref_bytes = 16 * 1024;
    budget.max_text_bytes = 64 * 1024;
    budget.max_css_match_work = 100_000;
    budget.max_sub_svg_depth = 1;
    budget.max_sub_svg_count = 4;
    budget.max_side = 256;
    budget.max_pixels = 256 * 256;
    budget.max_alloc_bytes = 4 * 1024 * 1024;

    SvgOptions {
        budget,
        ..SvgOptions::default()
    }
}

fuzz_target!(|data: &[u8]| {
    let options = fuzz_options();
    if let Ok(compiled) = compile_svg(data, &options) {
        let _ = preflight_compiled_svg_dimensions(&compiled, &options);
        let _ = render_compiled_svg_pixmap(&compiled, 64, &options);
        let _ = render_compiled_svg_pixmap_at(&compiled, Duration::from_millis(500), 64, &options);
    }

    if data.len() <= 16 * 1024
        && let Ok(body) = core::str::from_utf8(data)
    {
        let _ = compile_icon_plan(body, [0.0, 0.0, 24.0, 24.0], 32, [0, 0, 0, 255], 1.0);
    }
});
