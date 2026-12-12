//! Standalone zero-import `wasm32-unknown-unknown` Mermaid parser, layout, and SVG engine loaded
//! lazily by `rune-mermaid` on browser targets and executed off-thread inside an `RW01` Web
//! Worker.
//!
//! Compiles all 17 diagram parsers, Sugiyama layout, edge routing, vector canvas, and SVG
//! serialization directly from `crates/rune-mermaid/src/*` against the zero-dependency,
//! zero-import `mermaid-rune-shim`. Missing text measurements are returned as compact
//! `REPLY_NEED_MEASURES` lists before Sugiyama layout runs, supplied back via
//! `OP_SUPPLY_AND_RENDER`, and cached per `font_epoch` alongside an 8-slot LRU `SteadyMemory`
//! table keyed by `(FenceKey, font_epoch)` so streaming fences never round-trip `SteadyMemory`
//! across JS<->Wasm.

#![deny(unsafe_op_in_unsafe_fn)]

use std::alloc::{Layout, alloc as heap_alloc, dealloc as heap_dealloc};
use std::cell::RefCell;
use std::rc::Rc;

use rune::Color;
use rune::text::{MeasureKey, MeasureVal};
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
use steady_mem::SteadyMemory;
use wire::worker::{
    FENCE_SLOT_CAP, FenceKey, FontBits, MAX_WORKER_INPUT_BYTES, MAX_WORKER_OUTPUT_BYTES,
    MeasureAnswer, MeasureQuery, SpanKey, SuppliedMeasure, WorkerReply, WorkerRequest,
    decode_worker_request, encode_worker_reply,
};
use wire::{
    FLAG_GROWING, FLAG_INCLUDE_OPS, FLAG_RESET_FENCE_SLOT, FLAG_SVG_FRAMED, FLAG_USE_FENCE_SLOT,
    MAX_SRC_BYTES, MAX_STYLE_BYTES, decode_style_request, encode_scene_result, encode_svg_result,
};

const MAX_ALLOC_BYTES: usize = 4 * 1024 * 1024;
const KEEP_OUTPUT_CAP: usize = 512 * 1024;
const MAX_INTERNED_FAMILIES: usize = 32;
const MAX_FAMILY_BYTES: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
struct SteadySlotKey {
    fence: FenceKey,
    font_epoch: u64,
}

struct SteadySlot {
    key: SteadySlotKey,
    memory: Rc<SteadyMemory>,
    used: u64,
}

struct SteadySlots {
    entries: Vec<SteadySlot>,
    clock: u64,
}

impl SteadySlots {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            clock: 0,
        }
    }

    fn get(&mut self, key: SteadySlotKey) -> Option<Rc<SteadyMemory>> {
        let slot = self.entries.iter_mut().find(|s| s.key == key)?;
        self.clock = self.clock.wrapping_add(1);
        slot.used = self.clock;
        Some(Rc::clone(&slot.memory))
    }

    fn put(&mut self, key: SteadySlotKey, memory: Rc<SteadyMemory>) {
        self.clock = self.clock.wrapping_add(1);
        let used = self.clock;
        if let Some(slot) = self.entries.iter_mut().find(|s| s.key == key) {
            slot.memory = memory;
            slot.used = used;
            return;
        }
        while self.entries.len() >= FENCE_SLOT_CAP {
            let Some(oldest) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.used)
                .map(|(i, _)| i)
            else {
                break;
            };
            self.entries.swap_remove(oldest);
        }
        self.entries.push(SteadySlot { key, memory, used });
    }

    fn remove_key(&mut self, key: SteadySlotKey) {
        self.entries.retain(|s| s.key != key);
    }

    fn forget_fence(&mut self, fence: FenceKey) {
        self.entries.retain(|s| s.key.fence != fence);
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

struct GuestState {
    output: Vec<u8>,
    scratch: Vec<u8>,
    families: Vec<&'static str>,
    steady_slots: SteadySlots,
}

struct SingleThread<T>(RefCell<T>);

// SAFETY: `wasm32-unknown-unknown` without atomics is strictly single-threaded.
unsafe impl<T> Sync for SingleThread<T> {}

static STATE: SingleThread<GuestState> = SingleThread(RefCell::new(GuestState {
    output: Vec::new(),
    scratch: Vec::new(),
    families: Vec::new(),
    steady_slots: SteadySlots::new(),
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
    let title_size = parsed
        .title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map(|t| canvas::measure(t, canvas::title_font(paint)).size);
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
    let mut scene = s.with_title(parsed.title);
    scene.title_size = title_size;
    Ok(scene)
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

fn prepare_buf(buf: &mut Vec<u8>) {
    buf.clear();
    if buf.capacity() > KEEP_OUTPUT_CAP {
        buf.shrink_to(KEEP_OUTPUT_CAP);
    }
}

fn apply_supplied(items: Vec<SuppliedMeasure>) {
    for item in items {
        let key = MeasureKey {
            role: item.query.role,
            text: item.query.text,
            size_bits: item.query.font.size,
            weight_bits: item.query.font.weight,
            line_height_bits: item.query.font.line_height,
            italic: item.query.font.italic,
            max_w_bits: item.query.max_w_bits,
            spans: item
                .query
                .spans
                .into_iter()
                .map(|s| (s.start, s.end, s.size))
                .collect(),
        };
        let val = match item.answer {
            MeasureAnswer::Size { w, h, wrap } => MeasureVal::Size { w, h, wrap },
            MeasureAnswer::Lines(lines) => MeasureVal::Lines(lines),
        };
        rune::text::supply_measure(key, val);
    }
}

fn take_missing_queries() -> Vec<MeasureQuery> {
    rune::text::take_missing_measures()
        .into_iter()
        .map(|k| MeasureQuery {
            role: k.role,
            text: k.text,
            font: FontBits {
                size: k.size_bits,
                weight: k.weight_bits,
                line_height: k.line_height_bits,
                italic: k.italic,
            },
            max_w_bits: k.max_w_bits,
            spans: k
                .spans
                .into_iter()
                .map(|(start, end, size)| SpanKey { start, end, size })
                .collect(),
        })
        .collect()
}

fn finish_reply(reply: &WorkerReply) -> u32 {
    let mut st = STATE.0.borrow_mut();
    prepare_buf(&mut st.output);
    if encode_worker_reply(reply, &mut st.output).is_err()
        || st.output.len() > MAX_WORKER_OUTPUT_BYTES
    {
        st.output.clear();
        return 0;
    }
    st.output.len() as u32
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

/// Returns the linear-memory pointer of the most recent output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn out_ptr() -> u32 {
    let st = STATE.0.borrow();
    st.output.as_ptr().addr() as u32
}

/// Processes one zero-import `RW01` Worker RPC payload staged at `in_ptr[..in_len]`, writing the
/// encoded [`WorkerReply`] into [`out_ptr`] and returning its byte length (or `0` on invalid input
/// or wire overflow).
#[unsafe(no_mangle)]
pub extern "C" fn handle_request(in_ptr: u32, in_len: u32) -> u32 {
    // SAFETY: Host staged immutable request payload bytes via `alloc`.
    let Some(bytes) = (unsafe { guest_slice(in_ptr, in_len, MAX_WORKER_INPUT_BYTES) }) else {
        return 0;
    };
    let Ok(req) = decode_worker_request(bytes) else {
        return 0;
    };
    match req {
        WorkerRequest::RenderScene {
            flags,
            font_epoch,
            fence,
            src,
            style_bytes,
            supplied,
        } => handle_render_scene(flags, font_epoch, fence, &src, &style_bytes, supplied),
        WorkerRequest::RenderSvg {
            flags,
            font_epoch,
            src,
            style_bytes,
            supplied,
        } => handle_render_svg(flags, font_epoch, &src, &style_bytes, supplied),
        WorkerRequest::IsSupported { max_items, src } => {
            let ok = parser::parse_with(&src, max_items as usize).is_some();
            finish_reply(&WorkerReply::Supported(ok))
        }
        WorkerRequest::ForgetFence(fence) => {
            STATE.0.borrow_mut().steady_slots.forget_fence(fence);
            finish_reply(&WorkerReply::Ack)
        }
        WorkerRequest::ClearCache => {
            rune::text::clear_cache();
            STATE.0.borrow_mut().steady_slots.clear();
            finish_reply(&WorkerReply::Ack)
        }
        WorkerRequest::SupplyMeasures {
            font_epoch,
            supplied,
        } => {
            rune::text::begin_pass(font_epoch);
            apply_supplied(supplied);
            finish_reply(&WorkerReply::Ack)
        }
    }
}

fn handle_render_scene(
    flags: u32,
    font_epoch: u64,
    fence: Option<FenceKey>,
    src: &str,
    style_bytes: &[u8],
    supplied: Vec<SuppliedMeasure>,
) -> u32 {
    let Ok(mut style_req) = decode_style_request(style_bytes) else {
        return 0;
    };
    if let Some(name) = style_req.family_name.take() {
        style_req.style.font.family = intern_family(&name);
    }

    rune::text::begin_pass(font_epoch);
    apply_supplied(supplied);

    let growing = (flags & FLAG_GROWING) != 0;
    let include_ops = (flags & FLAG_INCLUDE_OPS) != 0;
    let use_slot = growing && (flags & FLAG_USE_FENCE_SLOT) != 0;
    let reset_slot = (flags & FLAG_RESET_FENCE_SLOT) != 0;
    let slot_key = use_slot
        .then(|| {
            fence.map(|f| SteadySlotKey {
                fence: f,
                font_epoch,
            })
        })
        .flatten();

    let prev_steady = if let Some(key) = slot_key {
        if reset_slot {
            None
        } else {
            STATE.0.borrow_mut().steady_slots.get(key)
        }
    } else {
        style_req.prev_steady.take().map(Rc::new)
    };

    let held = prev_steady.as_ref().map_or([0.0; 2], |m| m.size);
    let (mut result, mut next_steady) = if growing {
        let (res, mem) = layout::steady::build(prev_steady, || {
            try_scene(src, &style_req.style, style_req.hover)
        });
        (res, Some(mem))
    } else {
        (try_scene(src, &style_req.style, style_req.hover), None)
    };

    if rune::text::has_missing_measures() {
        return finish_reply(&WorkerReply::NeedMeasures(take_missing_queries()));
    }

    if growing {
        if let Ok(ref mut scene) = result {
            scene.size = [scene.size[0].max(held[0]), scene.size[1].max(held[1])];
        }
        if let Some(ref mut mem) = next_steady {
            mem.size = result.as_ref().map_or(held, |s| s.size);
        }
    }

    let wire_steady = if let Some(key) = slot_key {
        let mut st = STATE.0.borrow_mut();
        match &result {
            Ok(_) => {
                if let Some(mem) = next_steady.take() {
                    st.steady_slots.put(key, Rc::new(mem));
                }
            }
            Err(err) if !err.recoverable() => {
                st.steady_slots.remove_key(key);
            }
            Err(_) => {
                if reset_slot {
                    st.steady_slots.remove_key(key);
                }
            }
        }
        None
    } else {
        next_steady
    };

    let md01 = {
        let mut st = STATE.0.borrow_mut();
        prepare_buf(&mut st.scratch);
        if encode_scene_result(&result, wire_steady.as_ref(), include_ops, &mut st.scratch).is_err()
        {
            st.scratch.clear();
            return 0;
        }
        std::mem::take(&mut st.scratch)
    };
    finish_reply(&WorkerReply::Scene(md01))
}

fn handle_render_svg(
    flags: u32,
    font_epoch: u64,
    src: &str,
    style_bytes: &[u8],
    supplied: Vec<SuppliedMeasure>,
) -> u32 {
    let Ok(mut style_req) = decode_style_request(style_bytes) else {
        return 0;
    };
    if let Some(name) = style_req.family_name.take() {
        style_req.style.font.family = intern_family(&name);
    }

    rune::text::begin_pass(font_epoch);
    apply_supplied(supplied);

    let framed = (flags & FLAG_SVG_FRAMED) != 0;
    let scene_res = try_scene(src, &style_req.style, None);
    if rune::text::has_missing_measures() {
        return finish_reply(&WorkerReply::NeedMeasures(take_missing_queries()));
    }
    let result = scene_res.map(|scene| canvas::svg::render(&scene, &style_req.style, framed));
    if rune::text::has_missing_measures() {
        return finish_reply(&WorkerReply::NeedMeasures(take_missing_queries()));
    }

    let md01 = {
        let mut st = STATE.0.borrow_mut();
        prepare_buf(&mut st.scratch);
        if encode_svg_result(&result, &mut st.scratch).is_err() {
            st.scratch.clear();
            return 0;
        }
        std::mem::take(&mut st.scratch)
    };
    finish_reply(&WorkerReply::Svg(md01))
}

/// Legacy direct `MD01` scene export retained for export-table compatibility. Uses the current
/// internal `MeasureCache` without host imports.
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
    let (result, next_steady) = if growing {
        let (res, mem) = layout::steady::build(req.prev_steady.map(Rc::new), || {
            try_scene(src, &req.style, req.hover)
        });
        (res, Some(mem))
    } else {
        (try_scene(src, &req.style, req.hover), None)
    };

    let mut st = STATE.0.borrow_mut();
    prepare_buf(&mut st.output);
    if encode_scene_result(&result, next_steady.as_ref(), include_ops, &mut st.output).is_err() {
        st.output.clear();
        return 0;
    }
    st.output.len() as u32
}

/// Legacy direct `MD01` SVG export retained for export-table compatibility.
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
    prepare_buf(&mut st.output);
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
