//! Standalone `wasm32-unknown-unknown` Mermaid parser, layout, and SVG engine loaded lazily by
//! `rune-mermaid` on browser targets.
//!
//! Compiles all 17 diagram parsers, Sugiyama layout, edge routing, vector canvas, and SVG
//! serialization directly from `crates/rune-mermaid/src/*` against the zero-dependency
//! `mermaid-rune-shim`, importing only synchronous `env.measure_text` and `env.measure_lines`
//! host callbacks and returning strictly validated `MD01` binary wire payloads.

#![deny(unsafe_op_in_unsafe_fn)]

use std::alloc::{Layout, alloc as heap_alloc, dealloc as heap_dealloc};
use std::cell::RefCell;
use std::rc::Rc;

use rune::Color;
use rune::tok::Family;

#[allow(dead_code)]
mod canvas;
#[path = "../../../crates/rune-mermaid/src/chart/mod.rs"]
mod chart;
#[allow(dead_code)]
#[path = "../../../crates/rune-mermaid/src/error.rs"]
mod error;
#[path = "../../../crates/rune-mermaid/src/graph/mod.rs"]
mod graph;
#[allow(dead_code)]
#[path = "../../../crates/rune-mermaid/src/header.rs"]
mod header;
#[allow(dead_code)]
#[path = "../../../crates/rune-mermaid/src/layout/mod.rs"]
mod layout;
#[allow(dead_code)]
#[path = "../../../crates/rune-mermaid/src/parser.rs"]
mod parser;
#[path = "../../../crates/rune-mermaid/src/sequence/mod.rs"]
mod sequence;
#[allow(dead_code)]
#[path = "../../../crates/rune-mermaid/src/sheet.rs"]
mod sheet;
#[allow(dead_code)]
#[path = "../../../crates/rune-mermaid/src/steady_mem.rs"]
mod steady_mem;
#[allow(dead_code)]
#[path = "../../../crates/rune-mermaid/src/style.rs"]
mod style;
#[allow(dead_code)]
#[path = "../../../crates/rune-mermaid/src/syntax.rs"]
mod syntax;
#[allow(dead_code)]
#[path = "../../../crates/rune-mermaid/src/wire/mod.rs"]
mod wire;

pub use canvas::model::Hover;
pub use error::MermaidError;
pub(crate) use sheet::{
    EdgeStyle, NodeStyle, StyleSheet, adapt_fill, adapt_stroke, oklab_mix, parse_color_spec,
    parse_edge_style_props, parse_px, parse_style_props,
};
pub use style::DiagramStyle;
pub(crate) use style::{MAX_DEPTH, MAX_ITEMS, MAX_ITEMS_CEILING};
pub(crate) use syntax::{Cur, clean, clean_quoted, keyword, parse_title_rest, statements, word};

use canvas::Scene;
use parser::{Diagram, try_parse_with};
use wire::{
    FLAG_GROWING, FLAG_INCLUDE_OPS, FLAG_SVG_FRAMED, MAX_SRC_BYTES, MAX_STYLE_BYTES,
    decode_style_request, encode_scene_result, encode_svg_result,
};

const MAX_ALLOC_BYTES: usize = 4 * 1024 * 1024;
const KEEP_OUTPUT_CAP: usize = 1024 * 1024;
const MAX_INTERNED_FAMILIES: usize = 32;
const MAX_FAMILY_BYTES: usize = 256;

struct GuestState {
    output: Vec<u8>,
    families: Vec<&'static str>,
}

struct SingleThread<T>(RefCell<T>);

// SAFETY: `wasm32-unknown-unknown` without atomics is strictly single-threaded.
unsafe impl<T> Sync for SingleThread<T> {}

static STATE: SingleThread<GuestState> = SingleThread(RefCell::new(GuestState {
    output: Vec::new(),
    families: Vec::new(),
}));

fn intern_family(name: &str) -> Family {
    if name.is_empty() || name.len() > MAX_FAMILY_BYTES {
        return Family::Sans;
    }
    let mut st = STATE.0.borrow_mut();
    if let Some(&existing) = st.families.iter().find(|&&s| s == name) {
        return Family::Named(existing);
    }
    if st.families.len() >= MAX_INTERNED_FAMILIES {
        return Family::Sans;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    st.families.push(leaked);
    Family::Named(leaked)
}

fn try_scene(
    src: &str,
    paint: &DiagramStyle,
    hover: Option<(Hover, Color)>,
) -> Result<Scene, MermaidError> {
    let parsed = try_parse_with(src, paint.max_items)?;
    let layered = matches!(
        parsed.diagram,
        Diagram::Flowchart(_)
            | Diagram::State(_)
            | Diagram::Class(_)
            | Diagram::Er(_)
            | Diagram::Requirement(_)
            | Diagram::C4(_)
    );
    let drawn = match &parsed.diagram {
        Diagram::Flowchart(f) => graph::flowchart::draw(f, paint, hover),
        Diagram::Sequence(s) => sequence::draw(s, paint),
        Diagram::State(s) => graph::state::draw(s, paint, hover),
        Diagram::Class(c) => graph::class::draw(c, paint, hover),
        Diagram::Er(e) => graph::er::draw(e, paint, hover),
        Diagram::Gantt(g) => chart::gantt::draw(g, paint),
        Diagram::Pie(p) => chart::pie::draw(p, paint),
        Diagram::Mindmap(m) => chart::mindmap::draw(m, paint),
        Diagram::Timeline(t) => chart::timeline::draw(t, paint),
        Diagram::Journey(j) => chart::journey::draw(j, paint),
        Diagram::Git(g) => chart::git::draw(g, paint),
        Diagram::Quadrant(q) => chart::quadrant::draw(q, paint),
        Diagram::XyChart(x) => chart::xychart::draw(x, paint),
        Diagram::Sankey(s) => chart::sankey::draw(s, paint),
        Diagram::Block(b) => graph::block::draw(b, paint),
        Diagram::Requirement(r) => graph::requirement::draw(r, paint, hover),
        Diagram::C4(c) => graph::c4::draw(c, paint, hover),
    };
    let Some(s) = drawn else {
        return Err(if layered {
            MermaidError::LayoutLimitExceeded {
                diagram: parsed.kind,
            }
        } else {
            MermaidError::NoItems {
                diagram: parsed.kind,
                line: None,
                statement: None,
            }
        });
    };
    Ok(s.with_title(parsed.title))
}

unsafe fn guest_slice<'a>(ptr: u32, len: u32, max_len: usize) -> Option<&'a [u8]> {
    let n = len as usize;
    if n == 0 {
        return Some(&[]);
    }
    if ptr == 0 || n > max_len {
        return None;
    }
    let raw = core::ptr::with_exposed_provenance::<u8>(ptr as usize);
    // SAFETY: Caller guarantees `ptr..ptr + len` was allocated via `alloc(len)` and remains
    // live and immutable for the duration of the FFI entrypoint.
    Some(unsafe { core::slice::from_raw_parts(raw, n) })
}

fn prepare_output(st: &mut GuestState) {
    st.output.clear();
    if st.output.capacity() > KEEP_OUTPUT_CAP {
        st.output.shrink_to(KEEP_OUTPUT_CAP);
    }
}

/// Allocates `len` unaligned bytes in guest linear memory for host input staging.
/// Returns `0` when `len == 0`, exceeds `MAX_ALLOC_BYTES`, or allocation fails.
#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: u32) -> u32 {
    let n = len as usize;
    if n == 0 || n > MAX_ALLOC_BYTES {
        return 0;
    }
    let Ok(layout) = Layout::from_size_align(n, 1) else {
        return 0;
    };
    // SAFETY: `n > 0` and alignment is 1, so `layout` is valid and non-zero-sized.
    let ptr = unsafe { heap_alloc(layout) };
    if ptr.is_null() {
        return 0;
    }
    ptr.expose_provenance() as u32
}

/// Releases a buffer previously allocated via [`alloc`].
#[unsafe(no_mangle)]
pub extern "C" fn dealloc(ptr: u32, len: u32) {
    let n = len as usize;
    if ptr == 0 || n == 0 || n > MAX_ALLOC_BYTES {
        return;
    }
    let Ok(layout) = Layout::from_size_align(n, 1) else {
        return;
    };
    let raw = core::ptr::with_exposed_provenance_mut::<u8>(ptr as usize);
    // SAFETY: `ptr` and `len` match a live allocation previously returned by `alloc(len)`.
    unsafe { heap_dealloc(raw, layout) };
}

/// Returns the linear-memory pointer of the most recent `MD01` output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn out_ptr() -> u32 {
    let st = STATE.0.borrow();
    st.output.as_ptr().addr() as u32
}

/// Parses and lays out `src_ptr[..src_len]` using the `MD01` style request at
/// `style_ptr[..style_len]`, writing an `MD01` scene response into [`out_ptr`] and returning its
/// byte length (or `0` on invalid input or wire overflow).
#[unsafe(no_mangle)]
pub extern "C" fn render_scene(
    src_ptr: u32,
    src_len: u32,
    style_ptr: u32,
    style_len: u32,
    flags: u32,
) -> u32 {
    // SAFETY: Host staged immutable UTF-8 source and style request buffers via `alloc`.
    let Some(src_bytes) = (unsafe { guest_slice(src_ptr, src_len, MAX_SRC_BYTES) }) else {
        return 0;
    };
    let Ok(src) = core::str::from_utf8(src_bytes) else {
        return 0;
    };
    // SAFETY: Host staged the immutable `MD01` style request via `alloc`.
    let Some(style_bytes) = (unsafe { guest_slice(style_ptr, style_len, MAX_STYLE_BYTES) }) else {
        return 0;
    };
    let Ok(mut req) = decode_style_request(style_bytes) else {
        return 0;
    };
    if let Some(name) = req.family_name.take() {
        req.style.font.family = intern_family(&name);
    }

    let growing = (flags & FLAG_GROWING) != 0;
    let include_ops = (flags & FLAG_INCLUDE_OPS) != 0;
    let (mut result, next_steady) = if growing {
        let (res, mem) = layout::steady::build(req.prev_steady.map(Rc::new), || {
            try_scene(src, &req.style, req.hover)
        });
        (res, Some(mem))
    } else {
        (try_scene(src, &req.style, req.hover), None)
    };

    if let Ok(ref mut scene) = result
        && let Some(ref title) = scene.title
    {
        scene.title_size = Some(canvas::measure(title, canvas::title_font(&req.style)).size);
    }

    let mut st = STATE.0.borrow_mut();
    prepare_output(&mut st);
    if encode_scene_result(&result, next_steady.as_ref(), include_ops, &mut st.output).is_err() {
        st.output.clear();
        return 0;
    }
    st.output.len() as u32
}

/// Parses, lays out, and serializes `src_ptr[..src_len]` as a static SVG document using the `MD01`
/// style request at `style_ptr[..style_len]`, writing an `MD01` SVG response into [`out_ptr`] and
/// returning its byte length (or `0` on invalid input or wire overflow).
#[unsafe(no_mangle)]
pub extern "C" fn render_svg(
    src_ptr: u32,
    src_len: u32,
    style_ptr: u32,
    style_len: u32,
    flags: u32,
) -> u32 {
    // SAFETY: Host staged immutable UTF-8 source and style request buffers via `alloc`.
    let Some(src_bytes) = (unsafe { guest_slice(src_ptr, src_len, MAX_SRC_BYTES) }) else {
        return 0;
    };
    let Ok(src) = core::str::from_utf8(src_bytes) else {
        return 0;
    };
    // SAFETY: Host staged the immutable `MD01` style request via `alloc`.
    let Some(style_bytes) = (unsafe { guest_slice(style_ptr, style_len, MAX_STYLE_BYTES) }) else {
        return 0;
    };
    let Ok(mut req) = decode_style_request(style_bytes) else {
        return 0;
    };
    if let Some(name) = req.family_name.take() {
        req.style.font.family = intern_family(&name);
    }

    let framed = (flags & FLAG_SVG_FRAMED) != 0;
    let result = try_scene(src, &req.style, None)
        .map(|scene| canvas::svg::render(&scene, &req.style, framed));

    let mut st = STATE.0.borrow_mut();
    prepare_output(&mut st);
    if encode_svg_result(&result, &mut st.output).is_err() {
        st.output.clear();
        return 0;
    }
    st.output.len() as u32
}

/// Returns `1` if `src_ptr[..src_len]` parses as a supported Mermaid diagram under `max_items`,
/// or `0` otherwise.
#[unsafe(no_mangle)]
pub extern "C" fn is_supported(src_ptr: u32, src_len: u32, max_items: u32) -> u32 {
    // SAFETY: Host staged immutable UTF-8 source buffer via `alloc`.
    let Some(src_bytes) = (unsafe { guest_slice(src_ptr, src_len, MAX_SRC_BYTES) }) else {
        return 0;
    };
    let Ok(src) = core::str::from_utf8(src_bytes) else {
        return 0;
    };
    u32::from(parser::parse_with(src, max_items as usize).is_some())
}
