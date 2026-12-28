//! Unit tests for `rune strip-panics`.

use std::path::PathBuf;

use wasmparser::{DataKind, Operator, Parser, Payload};

use crate::args::{Command, help_text, is_builtin_topic, parse, render_list_with_dirs};
use crate::split::patch::{write_custom_section, write_section, write_sleb128_i64, write_str, write_uleb128_u32};
use crate::strip_panics::symbols::{classify_panic_entry, demangle_symbol, is_debug_fmt_impl};
use crate::strip_panics::{
    PANIC_NOTIFY_SYMBOL, RewriteKind, StripPanicsArgs, StripPanicsOptions, strip_panics_bytes,
};

struct TestFunc<'a> {
    ty: u32,
    name: &'a str,
    body: Vec<u8>,
    export: Option<&'a str>,
}

fn build_test_wasm(
    types: &[(&[u8], &[u8])],
    funcs: &[TestFunc<'_>],
    data: &[(u32, &[u8])],
    with_names: bool,
    with_data_count: bool,
    table_funcs: &[u32],
) -> Vec<u8> {
    let mut out = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

    // Type section (1)
    let mut ty_sec = Vec::new();
    write_uleb128_u32(types.len() as u32, &mut ty_sec);
    for (params, results) in types {
        ty_sec.push(0x60);
        write_uleb128_u32(params.len() as u32, &mut ty_sec);
        ty_sec.extend_from_slice(params);
        write_uleb128_u32(results.len() as u32, &mut ty_sec);
        ty_sec.extend_from_slice(results);
    }
    write_section(1, &ty_sec, &mut out);

    // Function section (3)
    let mut fn_sec = Vec::new();
    write_uleb128_u32(funcs.len() as u32, &mut fn_sec);
    for f in funcs {
        write_uleb128_u32(f.ty, &mut fn_sec);
    }
    write_section(3, &fn_sec, &mut out);

    // Optional table section (4)
    if !table_funcs.is_empty() {
        let mut tbl = Vec::new();
        write_uleb128_u32(1, &mut tbl);
        tbl.push(0x70); // funcref
        tbl.push(0x00); // min only
        write_uleb128_u32(table_funcs.len() as u32, &mut tbl);
        write_section(4, &tbl, &mut out);
    }

    // Memory section (5): 1 page
    write_section(5, &[0x01, 0x00, 0x01], &mut out);

    // Export section (7)
    let exports: Vec<(usize, &str)> =
        funcs.iter().enumerate().filter_map(|(i, f)| f.export.map(|e| (i, e))).collect();
    if !exports.is_empty() {
        let mut exp_sec = Vec::new();
        write_uleb128_u32(exports.len() as u32, &mut exp_sec);
        for (idx, name) in exports {
            write_str(name, &mut exp_sec);
            exp_sec.push(0x00);
            write_uleb128_u32(idx as u32, &mut exp_sec);
        }
        write_section(7, &exp_sec, &mut out);
    }

    // Optional element section (9)
    if !table_funcs.is_empty() {
        let mut elem = Vec::new();
        write_uleb128_u32(1, &mut elem);
        elem.extend_from_slice(&[0x00, 0x41, 0x00, 0x0B]);
        write_uleb128_u32(table_funcs.len() as u32, &mut elem);
        for &f in table_funcs {
            write_uleb128_u32(f, &mut elem);
        }
        write_section(9, &elem, &mut out);
    }

    // Optional DataCount section (12)
    if with_data_count {
        let mut dc = Vec::new();
        write_uleb128_u32(data.len() as u32, &mut dc);
        write_section(12, &dc, &mut out);
    }

    // Code section (10)
    let mut code_sec = Vec::new();
    write_uleb128_u32(funcs.len() as u32, &mut code_sec);
    for f in funcs {
        write_uleb128_u32(f.body.len() as u32, &mut code_sec);
        code_sec.extend_from_slice(&f.body);
    }
    write_section(10, &code_sec, &mut out);

    // Data section (11)
    if !data.is_empty() {
        let mut data_sec = Vec::new();
        write_uleb128_u32(data.len() as u32, &mut data_sec);
        for (off, bytes) in data {
            data_sec.push(0x00);
            data_sec.push(0x41);
            write_sleb128_i64(i64::from(*off as i32), &mut data_sec);
            data_sec.push(0x0B);
            write_uleb128_u32(bytes.len() as u32, &mut data_sec);
            data_sec.extend_from_slice(bytes);
        }
        write_section(11, &data_sec, &mut out);
    }

    // Name custom section (0)
    if with_names {
        let mut fn_names = Vec::new();
        write_uleb128_u32(funcs.len() as u32, &mut fn_names);
        for (i, f) in funcs.iter().enumerate() {
            write_uleb128_u32(i as u32, &mut fn_names);
            write_str(f.name, &mut fn_names);
        }
        let mut name_payload = Vec::new();
        name_payload.push(0x01); // function names subsection
        write_uleb128_u32(fn_names.len() as u32, &mut name_payload);
        name_payload.extend_from_slice(&fn_names);
        write_custom_section("name", &name_payload, &mut out);
    }

    out
}

fn read_bodies(wasm: &[u8]) -> Vec<Vec<u8>> {
    let mut bodies = Vec::new();
    for p in Parser::new(0).parse_all(wasm) {
        if let Payload::CodeSectionEntry(body) = p.expect("parse") {
            bodies.push(wasm[body.range()].to_vec());
        }
    }
    bodies
}

fn materialize_mem0(wasm: &[u8], size: usize) -> (Vec<u8>, usize, Option<u32>) {
    let mut mem = vec![0u8; size];
    let mut seg_count = 0usize;
    let mut data_count = None;
    for p in Parser::new(0).parse_all(wasm) {
        match p.expect("parse") {
            Payload::DataCountSection { count, .. } => data_count = Some(count),
            Payload::DataSection(r) => {
                for seg in r {
                    let seg = seg.expect("seg");
                    seg_count += 1;
                    if let DataKind::Active { offset_expr, .. } = seg.kind {
                        let off = match offset_expr.get_operators_reader().read().expect("op") {
                            Operator::I32Const { value } => value as usize,
                            other => panic!("unexpected offset op: {other:?}"),
                        };
                        mem[off..off + seg.data.len()].copy_from_slice(seg.data);
                    }
                }
            }
            _ => {}
        }
    }
    (mem, seg_count, data_count)
}

#[test]
fn demangles_and_classifies_only_diverging_panic_entries() {
    assert_eq!(
        demangle_symbol("_ZN4core9panicking9panic_fmt17h0123456789abcdefE"),
        "core::panicking::panic_fmt"
    );
    assert_eq!(
        demangle_symbol("_RNvNtCs123_4core9panicking18panic_bounds_check"),
        "core::panicking::panic_bounds_check"
    );
    assert_eq!(
        demangle_symbol("core[1a2b3c]::result::unwrap_failed"),
        "core::result::unwrap_failed"
    );

    assert_eq!(
        classify_panic_entry("core::panicking::panic_fmt"),
        Some(RewriteKind::NotifyAndTrap)
    );
    assert_eq!(
        classify_panic_entry("core::panicking::panic_const::panic_const_div_by_zero"),
        Some(RewriteKind::NotifyAndTrap)
    );
    assert_eq!(
        classify_panic_entry("core::panicking::assert_failed::<u32, u32>"),
        Some(RewriteKind::NotifyAndTrap)
    );
    assert_eq!(
        classify_panic_entry("core::slice::index::slice_end_index_len_fail"),
        Some(RewriteKind::NotifyAndTrap)
    );
    assert_eq!(
        classify_panic_entry("alloc::alloc::handle_alloc_error"),
        Some(RewriteKind::TrapOnly)
    );
    assert_eq!(
        classify_panic_entry("core::panicking::panic_nounwind"),
        Some(RewriteKind::TrapOnly)
    );

    // Non-diverging helpers must NEVER be rewritten.
    for safe in [
        "std::panic::set_hook",
        "std::panic::take_hook",
        "std::panic::catch_unwind",
        "std::panicking::panic_count::count_panic",
        "core::panic::location::Location::caller",
        "rune::platform::web::panic_hook::install",
        "core::slice::index::slice_index_into_range",
    ] {
        assert_eq!(classify_panic_entry(safe), None, "must not rewrite {safe}");
    }

    let dbg_legacy = demangle_symbol("_ZN44_$LT$my..Err$u20$as$u20$core..fmt..Debug$GT$3fmt17h0123456789abcdefE");
    assert!(is_debug_fmt_impl(&dbg_legacy), "got {dbg_legacy}");
    let dbg_v0 = demangle_symbol("_RNvXs_C2myNtB2_3ErrNtNtCs9_4core3fmt5Debug3fmt");
    assert!(is_debug_fmt_impl(&dbg_v0), "got {dbg_v0}");
}

#[test]
fn rewrites_panics_wires_hook_and_collapses_dead_fmt_helpers() {
    // 0: () -> (), 1: (i32) -> (), 2: (i32, i32) -> i32
    let types: &[(&[u8], &[u8])] = &[(&[], &[]), (&[0x7F], &[]), (&[0x7F, 0x7F], &[0x7F])];
    let pad_nops = |n: usize| {
        let mut b = vec![0x00];
        b.extend(std::iter::repeat_n(0x01, n)); // nop
        b.push(0x0B);
        b
    };
    let funcs = [
        // 0: exported main -> calls panic_fmt (2), oom (3), set_hook (5)
        TestFunc {
            ty: 0,
            name: "app::main",
            body: vec![0x00, 0x41, 0x01, 0x10, 0x02, 0x10, 0x03, 0x10, 0x05, 0x0B],
            export: Some("main"),
        },
        // 1: exported __rune_panic_notify
        TestFunc {
            ty: 0,
            name: PANIC_NOTIFY_SYMBOL,
            body: pad_nops(4),
            export: Some(PANIC_NOTIFY_SYMBOL),
        },
        // 2: core::panicking::panic_fmt -> calls dead_fmt (4)
        TestFunc {
            ty: 1,
            name: "_ZN4core9panicking9panic_fmt17h0123456789abcdefE",
            body: {
                let mut b = vec![0x00, 0x10, 0x04];
                b.extend(std::iter::repeat_n(0x01, 20));
                b.push(0x0B);
                b
            },
            export: None,
        },
        // 3: alloc::alloc::handle_alloc_error (TrapOnly: must NOT call hook)
        TestFunc {
            ty: 0,
            name: "alloc::alloc::handle_alloc_error",
            body: pad_nops(12),
            export: None,
        },
        // 4: dead core::fmt::write helper (only called by panic_fmt)
        TestFunc {
            ty: 0,
            name: "core::fmt::write",
            body: pad_nops(30),
            export: None,
        },
        // 5: non-diverging std::panic::set_hook (must stay intact)
        TestFunc {
            ty: 0,
            name: "std::panic::set_hook",
            body: pad_nops(6),
            export: None,
        },
        // 6: table-referenced <my::Err as core::fmt::Debug>::fmt
        TestFunc {
            ty: 2,
            name: "<my::Err as core::fmt::Debug>::fmt",
            body: {
                let mut b = vec![0x00];
                b.extend(std::iter::repeat_n(0x01, 16));
                b.extend_from_slice(&[0x41, 0x01, 0x0B]);
                b
            },
            export: None,
        },
    ];
    let wasm = build_test_wasm(types, &funcs, &[], true, false, &[6]);

    let (out, summary) = strip_panics_bytes(&wasm, StripPanicsOptions::default()).expect("strip");
    assert!(summary.hook_wired);
    assert_eq!(summary.panic_funcs_rewritten, 2);
    assert_eq!(summary.debug_fmt_funcs_rewritten, 0);
    assert_eq!(summary.dce_funcs_collapsed, 1);
    assert!(summary.code_bytes_saved > 50);

    let bodies = read_bodies(&out);
    assert_eq!(bodies[1], pad_nops(4)); // hook preserved
    assert_eq!(bodies[2], vec![0x00, 0x10, 0x01, 0x00, 0x0B]); // call 1; unreachable; end
    assert_eq!(bodies[3], vec![0x00, 0x00, 0x0B]); // OOM traps without calling hook
    assert_eq!(bodies[4], vec![0x00, 0x00, 0x0B]); // dead fmt helper collapsed
    assert_eq!(bodies[5], pad_nops(6)); // set_hook preserved
    assert_eq!(bodies[6].len(), 20); // Debug::fmt preserved when opt-in is off

    // With --no-hook and --strip-debug-fmt
    let opts = StripPanicsOptions { use_hook: false, strip_debug_fmt: true, ..Default::default() };
    let (out2, s2) = strip_panics_bytes(&wasm, opts).expect("strip2");
    assert!(!s2.hook_wired);
    assert_eq!(s2.debug_fmt_funcs_rewritten, 1);
    let bodies2 = read_bodies(&out2);
    assert_eq!(bodies2[2], vec![0x00, 0x00, 0x0B]);
    assert_eq!(bodies2[6], vec![0x00, 0x41, 0x00, 0x0B]); // Ok(())
}

#[test]
fn scrubs_location_and_packed_paths_preserving_neighbors_and_urls() {
    let base = 64u32;
    let mut blob = Vec::new();
    // Packed non-path literal right before a known-root path, followed by a URL and a custom path.
    blob.extend_from_slice(b"hellocrates/rune/src/lib.rs");
    blob.extend_from_slice(b"world");
    blob.extend_from_slice(b"https://docs.rs");
    let custom_off = base + blob.len() as u32;
    let custom_path = b"my_app/src/widget.rs";
    blob.extend_from_slice(custom_path);
    // Align to 4 bytes and append a core::panic::Location (ptr, len, line, col) for custom_path.
    while blob.len() % 4 != 0 {
        blob.push(0);
    }
    let loc_off = base as usize + blob.len();
    blob.extend_from_slice(&custom_off.to_le_bytes());
    blob.extend_from_slice(&(custom_path.len() as u32).to_le_bytes());
    blob.extend_from_slice(&42u32.to_le_bytes());
    blob.extend_from_slice(&9u32.to_le_bytes());

    let wasm = build_test_wasm(&[(&[], &[])], &[], &[(base, &blob)], true, true, &[]);
    let (out, summary) = strip_panics_bytes(&wasm, StripPanicsOptions::default()).expect("strip");
    assert_eq!(summary.locations_scrubbed, 1);
    assert_eq!(summary.paths_scrubbed, 2);
    assert!(summary.path_bytes_zeroed >= b"crates/rune/src/lib.rs".len() + custom_path.len());
    assert!(summary.data_bytes_saved > 0);

    let (mem, seg_count, data_count) = materialize_mem0(&out, 256);
    assert_eq!(data_count, Some(seg_count as u32));
    assert_eq!(&mem[64..69], b"hello");
    assert!(mem[69..69 + b"crates/rune/src/lib.rs".len()].iter().all(|&b| b == 0));
    let world_start = 69 + b"crates/rune/src/lib.rs".len();
    assert_eq!(&mem[world_start..world_start + 5], b"world");
    assert_eq!(&mem[world_start + 5..world_start + 20], b"https://docs.rs");
    assert!(mem[custom_off as usize..custom_off as usize + custom_path.len()].iter().all(|&b| b == 0));
    // Location keeps non-null ptr, zeroes len/line/col.
    assert_eq!(&mem[loc_off..loc_off + 4], &custom_off.to_le_bytes());
    assert!(mem[loc_off + 4..loc_off + 16].iter().all(|&b| b == 0));

    // --keep-paths leaves data untouched.
    let (kept, ks) = strip_panics_bytes(
        &wasm,
        StripPanicsOptions { scrub_paths: false, ..Default::default() },
    )
    .expect("keep");
    assert_eq!(ks.paths_scrubbed, 0);
    let (kmem, _, _) = materialize_mem0(&kept, 256);
    assert_eq!(&kmem[64..64 + blob.len()], blob.as_slice());
}

#[test]
fn requires_name_section_unless_allow_unnamed() {
    let funcs = [TestFunc { ty: 0, name: "f", body: vec![0x00, 0x0B], export: Some("f") }];
    let wasm = build_test_wasm(&[(&[], &[])], &funcs, &[(16, b"crates/rune/src/a.rs")], false, false, &[]);
    assert!(strip_panics_bytes(&wasm, StripPanicsOptions::default()).is_err());
    let (_, summary) = strip_panics_bytes(
        &wasm,
        StripPanicsOptions { allow_unnamed: true, ..Default::default() },
    )
    .expect("allow unnamed");
    assert_eq!(summary.paths_scrubbed, 1);
}

#[test]
fn cli_registration_and_arg_parsing() {
    assert!(is_builtin_topic("strip-panics"));
    assert!(render_list_with_dirs(&[]).contains("strip-panics"));
    assert!(help_text(Some("strip-panics")).contains("rune strip-panics <input.wasm>"));

    let argv = [
        "rune",
        "strip-panics",
        "in.wasm",
        "-o",
        "out.wasm",
        "--no-hook",
        "--strip-debug-fmt",
        "--allow-unnamed",
        "--json",
    ]
    .map(String::from);
    assert_eq!(
        parse(&argv).expect("parse"),
        Command::StripPanics(StripPanicsArgs {
            input: PathBuf::from("in.wasm"),
            output: PathBuf::from("out.wasm"),
            options: StripPanicsOptions {
                use_hook: false,
                scrub_paths: true,
                strip_debug_fmt: true,
                dce: true,
                allow_unnamed: true,
            },
            json: true,
        })
    );
}
