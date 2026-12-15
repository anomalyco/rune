//! Unit and end-to-end tests for `rune split` using synthesized `--emit-relocs` WASM binaries.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use wasmparser::{ExternalKind, Operator, Parser, Payload, Validator};

use crate::args::{Command, help_text, is_builtin_topic, parse, render_list_with_dirs};
use crate::external::is_builtin_command;
use crate::split::abi::{
    MAIN_IMPORT_MODULE, SHARED_IMPORT_MODULE, SPLIT_POINTS_SECTION, is_valid_build_id,
    parse_split_points,
};
use crate::split::emit::{
    read_build_id, strip_build_id_section, write_custom_section, write_section, write_sleb128_i64,
    write_str, write_uleb128_u32,
};
use crate::split::manifest::{SplitManifest, chunk_filename, finalize_manifest_dir};
use crate::split::{SplitArgs, SplitMode, split_wasm_bytes, split_wasm_file};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-split-test-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

struct FixtureOptions {
    beta_const: i32,
    beta_data: Vec<u8>,
    extra_beta_helper: bool,
    include_shared: bool,
    include_relocs: bool,
    split_points_text: Option<String>,
}

impl Default for FixtureOptions {
    fn default() -> Self {
        Self {
            beta_const: 202,
            beta_data: b"BETA_ONLY".to_vec(),
            extra_beta_helper: false,
            include_shared: true,
            include_relocs: true,
            split_points_text: Some("feature_a_entry\talpha\nfeature_b_entry\tbeta\n".into()),
        }
    }
}

/// Synthesizes a valid WebAssembly binary with `--emit-relocs` (`linking`, `reloc.CODE`,
/// `reloc.DATA`), `wasm-bindgen`-style host imports, `__stack_pointer`, active table elements,
/// per-chunk + shared data segments, and `.rune_split_points`.
fn build_fixture_wasm(opts: &FixtureOptions) -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    let mut section_ord = 0u32;

    // 0: Type section: type 0 = () -> i32, type 1 = (i32) -> i32
    let mut sec_type = Vec::new();
    write_uleb128_u32(2, &mut sec_type);
    sec_type.extend_from_slice(&[0x60, 0x00, 0x01, 0x7F]);
    sec_type.extend_from_slice(&[0x60, 0x01, 0x7F, 0x01, 0x7F]);
    write_section(1, &sec_type, &mut wasm);
    section_ord += 1;

    // 1: Import section: func 0 = wbg::__wbg_log (type 1), func 1 = ./snippets/app/inline0.js::js_helper (type 0)
    let mut sec_imp = Vec::new();
    write_uleb128_u32(2, &mut sec_imp);
    write_str("wbg", &mut sec_imp);
    write_str("__wbg_log", &mut sec_imp);
    sec_imp.extend_from_slice(&[0x00, 0x01]);
    write_str("./snippets/app/inline0.js", &mut sec_imp);
    write_str("js_helper", &mut sec_imp);
    sec_imp.extend_from_slice(&[0x00, 0x00]);
    write_section(2, &sec_imp, &mut wasm);
    section_ord += 1;

    // Defined functions (indices start at 2):
    // 2: main_entry () -> i32
    // 3: main_helper (i32) -> i32
    // 4: feature_a_entry () -> i32
    // 5: alpha_private () -> i32
    // 6: feature_b_entry () -> i32
    // 7: beta_private () -> i32
    // 8: shared_util () -> i32
    // 9: shared_leaf () -> i32
    // [optional 10: beta_extra () -> i32]
    let mut def_types = vec![0u32, 1, 0, 0, 0, 0, 0, 0];
    if opts.extra_beta_helper {
        def_types.push(0);
    }
    let mut sec_fn = Vec::new();
    write_uleb128_u32(def_types.len() as u32, &mut sec_fn);
    for &t in &def_types {
        write_uleb128_u32(t, &mut sec_fn);
    }
    write_section(3, &sec_fn, &mut wasm);
    section_ord += 1;

    // Table section: table 0 funcref initial=2
    let sec_tab = [0x01, 0x70, 0x00, 0x02];
    write_section(4, &sec_tab, &mut wasm);
    section_ord += 1;

    // Memory section: memory 0 initial=1
    let sec_mem = [0x01, 0x00, 0x01];
    write_section(5, &sec_mem, &mut wasm);
    section_ord += 1;

    // Global section: global 0 (__stack_pointer, mut i32 = 65536)
    let mut sec_glob = Vec::new();
    write_uleb128_u32(1, &mut sec_glob);
    sec_glob.extend_from_slice(&[0x7F, 0x01, 0x41]);
    write_sleb128_i64(65536, &mut sec_glob);
    sec_glob.push(0x0B);
    write_section(6, &sec_glob, &mut wasm);
    section_ord += 1;

    // Export section: main_entry -> func 2, memory -> mem 0
    let mut sec_exp = Vec::new();
    write_uleb128_u32(2, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x02]);
    write_str("memory", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x02, 0x00]);
    write_section(7, &sec_exp, &mut wasm);
    section_ord += 1;

    // Element section: table 0 slot 1 = func 3 (main_helper)
    let sec_elem = [0x01, 0x00, 0x41, 0x01, 0x0B, 0x01, 0x03];
    write_section(9, &sec_elem, &mut wasm);
    section_ord += 1;

    // Build function bodies and track exact reloc.CODE offsets relative to code section payload.
    let code_section_ord = section_ord;
    let mut sec_code = Vec::new();
    write_uleb128_u32(def_types.len() as u32, &mut sec_code);

    // Symbol indices in linking table:
    // 0..=9 (or 10) = functions 0..=9 (or 10)
    // data symbols start right after functions:
    let data_sym_base = 2 + def_types.len() as u32;
    let sym_main_data = data_sym_base;
    let sym_alpha_data = data_sym_base + 1;
    let sym_beta_data = data_sym_base + 2;
    let sym_shared_data = data_sym_base + 3;
    let mut code_relocs: Vec<(u8, u32, u32, Option<i32>)> = Vec::new();

    let push_body = |sec_code: &mut Vec<u8>,
                     relocs: &mut Vec<(u8, u32, u32, Option<i32>)>,
                     body: &[u8],
                     local_relocs: &[(u8, usize, u32, Option<i32>)]| {
        write_uleb128_u32(body.len() as u32, sec_code);
        let body_start = sec_code.len();
        sec_code.extend_from_slice(body);
        for &(ty, off, sym, addend) in local_relocs {
            relocs.push((ty, (body_start + off) as u32, sym, addend));
        }
    };

    // Func 2: main_entry -> js_helper() + main_helper(load(1024)) + feature_a_entry() + feature_b_entry()
    {
        let mut b = vec![0x00]; // 0 locals
        b.extend_from_slice(&[0x10, 0x01]); // call 1 (js_helper)
        let data_off = b.len() + 1;
        b.push(0x41);
        write_sleb128_i64(1024, &mut b); // i32.const 1024 (main_data)
        b.extend_from_slice(&[0x28, 0x02, 0x00]); // i32.load align=2 offset=0
        b.extend_from_slice(&[0x10, 0x03]); // call 3 (main_helper)
        b.push(0x6A); // i32.add
        b.extend_from_slice(&[0x10, 0x04]); // call 4 (feature_a_entry)
        b.push(0x6A); // i32.add
        b.extend_from_slice(&[0x10, 0x06]); // call 6 (feature_b_entry)
        b.push(0x6A); // i32.add
        b.push(0x0B); // end
        push_body(&mut sec_code, &mut code_relocs, &b, &[(4, data_off, sym_main_data, Some(0))]);
    }
    // Func 3: main_helper(x) -> wbg_log(x + global.get 0)
    {
        let b = vec![0x00, 0x20, 0x00, 0x23, 0x00, 0x6A, 0x10, 0x00, 0x0B];
        push_body(&mut sec_code, &mut code_relocs, &b, &[]);
    }
    // Func 4: feature_a_entry() -> alpha_private() + [shared_util()] + main_helper(load(2048))
    {
        let mut b = vec![0x00];
        b.extend_from_slice(&[0x10, 0x05]); // call 5 (alpha_private)
        let data_off = b.len() + 1;
        b.push(0x41);
        write_sleb128_i64(2048, &mut b); // i32.const 2048 (alpha_data)
        b.extend_from_slice(&[0x28, 0x02, 0x00]); // i32.load
        b.extend_from_slice(&[0x10, 0x03]); // call 3 (main_helper)
        b.push(0x6A); // i32.add
        if opts.include_shared {
            b.extend_from_slice(&[0x10, 0x08]); // call 8 (shared_util)
            b.push(0x6A); // i32.add
        }
        b.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(4, data_off, sym_alpha_data, Some(0))]);
    }
    // Func 5: alpha_private() -> global.get 0 + 101
    {
        let mut b = vec![0x00, 0x23, 0x00, 0x41];
        write_sleb128_i64(101, &mut b);
        b.extend_from_slice(&[0x6A, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[]);
    }
    // Func 6: feature_b_entry() -> beta_private() + load(3072) + [shared_util()]
    {
        let mut b = vec![0x00];
        b.extend_from_slice(&[0x10, 0x07]); // call 7 (beta_private)
        let data_off = b.len() + 1;
        b.push(0x41);
        write_sleb128_i64(3072, &mut b); // i32.const 3072 (beta_data)
        b.extend_from_slice(&[0x28, 0x02, 0x00]); // i32.load
        b.push(0x6A);
        if opts.include_shared {
            b.extend_from_slice(&[0x10, 0x08]); // call 8 (shared_util)
            b.push(0x6A);
        }
        b.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(4, data_off, sym_beta_data, Some(0))]);
    }
    // Func 7: beta_private() -> beta_const [+ beta_extra()]
    {
        let mut b = vec![0x00, 0x41];
        write_sleb128_i64(opts.beta_const as i64, &mut b);
        if opts.extra_beta_helper {
            b.extend_from_slice(&[0x10, 0x0A, 0x6A]); // call 10 (beta_extra); i32.add
        }
        b.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &b, &[]);
    }
    // Func 8: shared_util() -> shared_leaf() + load(4096)
    {
        let mut b = vec![0x00, 0x10, 0x09];
        let data_off = b.len() + 1;
        b.push(0x41);
        write_sleb128_i64(4096, &mut b); // i32.const 4096 (shared_data)
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(4, data_off, sym_shared_data, Some(0))]);
    }
    // Func 9: shared_leaf() -> 77
    {
        let mut b = vec![0x00, 0x41];
        write_sleb128_i64(77, &mut b);
        b.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &b, &[]);
    }
    if opts.extra_beta_helper {
        let mut b = vec![0x00, 0x41];
        write_sleb128_i64(333, &mut b);
        b.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &b, &[]);
    }
    write_section(10, &sec_code, &mut wasm);
    section_ord += 1;

    // Data section: 4 active segments on memory 0
    let data_section_ord = section_ord;
    let data_defs: [(i64, &[u8]); 4] = [
        (1024, b"MAIN_DATA"),
        (2048, b"ALPHA_ONLY"),
        (3072, &opts.beta_data),
        (4096, b"SHARED_BOTH"),
    ];
    let mut sec_data = Vec::new();
    write_uleb128_u32(data_defs.len() as u32, &mut sec_data);
    for (addr, payload) in &data_defs {
        sec_data.push(0x00); // active mem 0
        sec_data.push(0x41); // i32.const
        write_sleb128_i64(*addr, &mut sec_data);
        sec_data.push(0x0B); // end
        write_uleb128_u32(payload.len() as u32, &mut sec_data);
        sec_data.extend_from_slice(payload);
    }
    write_section(11, &sec_data, &mut wasm);

    // Custom section: `linking` (version 2, symbol table subsection 8)
    if opts.include_relocs {
        let mut symtab = Vec::new();
        let total_syms = data_sym_base + 4 + 1;
        write_uleb128_u32(total_syms, &mut symtab);
        // Func 0 & 1 (imports: UNDEFINED=0x10 | EXPLICIT_NAME=0x40)
        for (idx, name) in [(0u32, "__wbg_log"), (1, "js_helper")] {
            symtab.push(0); // SYMTAB_FUNCTION
            write_uleb128_u32(0x10 | 0x40, &mut symtab);
            write_uleb128_u32(idx, &mut symtab);
            write_str(name, &mut symtab);
        }
        let mut def_names = vec![
            "main_entry",
            "main_helper",
            "feature_a_entry",
            "alpha_private",
            "feature_b_entry",
            "beta_private",
            "shared_util",
            "shared_leaf",
        ];
        if opts.extra_beta_helper {
            def_names.push("beta_extra");
        }
        for (i, name) in def_names.iter().enumerate() {
            symtab.push(0); // SYMTAB_FUNCTION
            write_uleb128_u32(0, &mut symtab);
            write_uleb128_u32(2 + i as u32, &mut symtab);
            write_str(name, &mut symtab);
        }
        // Data symbols 0..4
        for (seg_idx, (name, (_, payload))) in ["main_data", "alpha_data", "beta_data", "shared_data"]
            .iter()
            .zip(data_defs.iter())
            .enumerate()
        {
            symtab.push(1); // SYMTAB_DATA
            write_uleb128_u32(0, &mut symtab);
            write_str(name, &mut symtab);
            write_uleb128_u32(seg_idx as u32, &mut symtab);
            write_uleb128_u32(0, &mut symtab);
            write_uleb128_u32(payload.len() as u32, &mut symtab);
        }
        // Global 0: __stack_pointer
        symtab.push(2); // SYMTAB_GLOBAL
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(0, &mut symtab);
        write_str("__stack_pointer", &mut symtab);

        let mut linking = Vec::new();
        write_uleb128_u32(2, &mut linking); // linking version 2
        linking.push(8); // WASM_SYMBOL_TABLE
        write_uleb128_u32(symtab.len() as u32, &mut linking);
        linking.extend_from_slice(&symtab);
        write_custom_section("linking", &linking, &mut wasm);

        // `reloc.CODE`
        let mut reloc_code = Vec::new();
        write_uleb128_u32(code_section_ord, &mut reloc_code);
        write_uleb128_u32(code_relocs.len() as u32, &mut reloc_code);
        for (ty, off, sym, addend) in &code_relocs {
            reloc_code.push(*ty);
            write_uleb128_u32(*off, &mut reloc_code);
            write_uleb128_u32(*sym, &mut reloc_code);
            if let Some(a) = addend {
                write_sleb128_i64(*a as i64, &mut reloc_code);
            }
        }
        write_custom_section("reloc.CODE", &reloc_code, &mut wasm);

        // `reloc.DATA` (empty relocation list targeting data section)
        let mut reloc_data = Vec::new();
        write_uleb128_u32(data_section_ord, &mut reloc_data);
        write_uleb128_u32(0, &mut reloc_data);
        write_custom_section("reloc.DATA", &reloc_data, &mut wasm);
    }

    if let Some(text) = &opts.split_points_text {
        write_custom_section(SPLIT_POINTS_SECTION, text.as_bytes(), &mut wasm);
    }

    Validator::new()
        .validate_all(&wasm)
        .expect("synthesized fixture wasm must be valid");
    wasm
}

struct ModuleSummary {
    exports: BTreeMap<String, ExternalKind>,
    imports: Vec<(String, String)>,
    defined_func_count: usize,
    has_call_indirect: bool,
    active_elem_slots: Vec<u32>,
    data_payloads: Vec<Vec<u8>>,
}

fn inspect_module(bytes: &[u8]) -> ModuleSummary {
    Validator::new()
        .validate_all(bytes)
        .expect("emitted wasm module must pass wasmparser::Validator");
    let mut exports = BTreeMap::new();
    let mut imports = Vec::new();
    let mut defined_func_count = 0usize;
    let mut has_call_indirect = false;
    let mut active_elem_slots = Vec::new();
    let mut data_payloads = Vec::new();

    for payload in Parser::new(0).parse_all(bytes) {
        match payload.expect("parse emitted wasm") {
            Payload::ExportSection(r) => {
                for e in r {
                    let e = e.expect("export");
                    exports.insert(e.name.to_string(), e.kind);
                }
            }
            Payload::ImportSection(r) => {
                for i in r {
                    let i = i.expect("import");
                    imports.push((i.module.to_string(), i.name.to_string()));
                }
            }
            Payload::FunctionSection(r) => {
                defined_func_count = r.count() as usize;
            }
            Payload::CodeSectionEntry(body) => {
                for op in body.get_operators_reader().expect("ops") {
                    if matches!(op.expect("op"), Operator::CallIndirect { .. }) {
                        has_call_indirect = true;
                    }
                }
            }
            Payload::ElementSection(r) => {
                for elem in r {
                    let elem = elem.expect("elem");
                    if let wasmparser::ElementKind::Active { offset_expr, .. } = elem.kind {
                        let mut base = 0u32;
                        for op in offset_expr.get_operators_reader() {
                            if let Operator::I32Const { value } = op.expect("op") {
                                base = value as u32;
                            }
                        }
                        if let wasmparser::ElementItems::Functions(fs) = elem.items {
                            for i in 0..fs.count() {
                                active_elem_slots.push(base + i);
                            }
                        }
                    }
                }
            }
            Payload::DataSection(r) => {
                for seg in r {
                    data_payloads.push(seg.expect("data").data.to_vec());
                }
            }
            _ => {}
        }
    }

    ModuleSummary {
        exports,
        imports,
        defined_func_count,
        has_call_indirect,
        active_elem_slots,
        data_payloads,
    }
}

#[test]
fn cli_parses_split_and_finalize_manifest_flags_and_help() {
    assert!(is_builtin_topic("split"));
    assert!(is_builtin_command("split"));
    assert!(help_text(Some("split")).contains("rune split <input.wasm>"));
    assert!(render_list_with_dirs(&[]).contains("split"));

    let parsed = parse(&svec(&[
        "rune",
        "split",
        "app.wasm",
        "--out-dir",
        "dist/web",
        "--pre-opt",
        "--manifest",
        "dist/custom.json",
    ]))
    .unwrap();
    assert_eq!(
        parsed,
        Command::Split(SplitArgs {
            mode: SplitMode::Split {
                input: PathBuf::from("app.wasm"),
                out_dir: PathBuf::from("dist/web"),
                pre_opt: true,
            },
            manifest: Some(PathBuf::from("dist/custom.json")),
        })
    );

    let fin = parse(&svec(&["rune", "split", "--finalize-manifest", "dist/web"])).unwrap();
    assert_eq!(
        fin,
        Command::Split(SplitArgs {
            mode: SplitMode::FinalizeManifest { dir: PathBuf::from("dist/web") },
            manifest: None,
        })
    );

    assert_eq!(
        parse(&svec(&["rune", "split", "--help"])).unwrap(),
        Command::Help(Some("split".to_string()))
    );
    assert!(parse(&svec(&["rune", "split"])).is_err());
    assert!(parse(&svec(&["rune", "split", "app.wasm"])).is_err());
    assert!(parse(&svec(&["rune", "split", "--finalize-manifest", "dist", "--pre-opt"])).is_err());
    assert!(parse(&svec(&["rune", "split", "app.wasm", "--out-dir", "d", "--unknown"])).is_err());
}

#[test]
fn abi_validates_split_points_and_rejects_missing_relocs_or_unknown_symbols() {
    assert!(parse_split_points(b"").is_err());
    assert!(parse_split_points(b"no_tab_here\n").is_err());
    assert!(parse_split_points(b"sym\tchunk\textra\n").is_err());
    assert!(parse_split_points(b"sym\tmain\n").is_err());
    assert!(parse_split_points(b"sym\tshared\n").is_err());
    assert!(parse_split_points(b"sym\tBadSlug\n").is_err());
    assert!(parse_split_points(b"dup\ta\ndup\tb\n").is_err());

    let no_split = build_fixture_wasm(&FixtureOptions {
        split_points_text: None,
        ..Default::default()
    });
    assert!(split_wasm_bytes(&no_split, false).unwrap_err().message.contains(SPLIT_POINTS_SECTION));

    let no_relocs = build_fixture_wasm(&FixtureOptions {
        include_relocs: false,
        ..Default::default()
    });
    assert!(split_wasm_bytes(&no_relocs, false).unwrap_err().message.contains("--emit-relocs"));

    let unknown_sym = build_fixture_wasm(&FixtureOptions {
        split_points_text: Some("does_not_exist\talpha\n".into()),
        ..Default::default()
    });
    assert!(split_wasm_bytes(&unknown_sym, false).unwrap_err().message.contains("does_not_exist"));

    let imported_sym = build_fixture_wasm(&FixtureOptions {
        split_points_text: Some("__wbg_log\talpha\n".into()),
        ..Default::default()
    });
    assert!(split_wasm_bytes(&imported_sym, false).unwrap_err().message.contains("imported/undefined"));
}

#[test]
fn splits_main_shared_and_feature_chunks_with_validation_and_dispatch() {
    let fixture = build_fixture_wasm(&FixtureOptions::default());
    let output = split_wasm_bytes(&fixture, false).expect("split fixture");

    assert!(is_valid_build_id(&output.manifest.build_id));
    assert_eq!(output.manifest.main.file, "main.wasm");
    let shared_meta = output.manifest.shared.as_ref().expect("shared chunk expected");
    assert!(shared_meta.file.starts_with("shared.") && shared_meta.file.ends_with(".wasm"));
    assert_eq!(output.manifest.chunks.len(), 2);
    assert_eq!(output.manifest.chunks[0].name, "alpha");
    assert_eq!(output.manifest.chunks[1].name, "beta");

    // Validate every emitted wasm binary and verify unified `rune_build_id`.
    for (file, bytes) in &output.files {
        Validator::new()
            .validate_all(bytes)
            .unwrap_or_else(|err| panic!("{file} failed validation: {err}"));
        assert_eq!(
            read_build_id(bytes).expect("read build id").as_deref(),
            Some(output.manifest.build_id.as_str()),
            "mismatched rune_build_id in {file}"
        );
    }

    // Inspect main.wasm.
    let main = inspect_module(&output.files["main.wasm"]);
    assert_eq!(main.exports.get("main_entry"), Some(&ExternalKind::Func));
    assert_eq!(main.exports.get("memory"), Some(&ExternalKind::Memory));
    assert_eq!(main.exports.get("__indirect_function_table"), Some(&ExternalKind::Table));
    assert_eq!(main.exports.get("__stack_pointer"), Some(&ExternalKind::Global));
    assert!(!main.exports.contains_key("feature_a_entry"));
    assert!(!main.exports.contains_key("feature_b_entry"));
    assert!(main.has_call_indirect, "main must dispatch split callees via call_indirect");
    assert!(main.imports.contains(&("wbg".into(), "__wbg_log".into())));
    assert!(main.imports.contains(&("./snippets/app/inline0.js".into(), "js_helper".into())));
    assert_eq!(main.data_payloads, vec![b"MAIN_DATA".to_vec()]);
    // main_entry + main_helper + 2 dispatch trampolines = 4 defined functions (no chunk bodies).
    assert_eq!(main.defined_func_count, 4);

    // Inspect shared.<hash12>.wasm: extracted ONCE, zero duplication.
    let shared = inspect_module(&output.files[&shared_meta.file]);
    assert_eq!(shared.defined_func_count, 2); // shared_util + shared_leaf
    assert_eq!(shared.exports.get("__rune_shared_shared_util"), Some(&ExternalKind::Func));
    assert_eq!(shared.data_payloads, vec![b"SHARED_BOTH".to_vec()]);
    assert!(shared.imports.contains(&(MAIN_IMPORT_MODULE.into(), "memory".into())));

    // Inspect alpha and beta chunks.
    let alpha_meta = &output.manifest.chunks[0];
    let beta_meta = &output.manifest.chunks[1];
    assert_eq!(alpha_meta.imports, vec!["main", "shared"]);
    assert_eq!(beta_meta.imports, vec!["main", "shared"]);

    let alpha = inspect_module(&output.files[&alpha_meta.file]);
    assert_eq!(alpha.exports.get("feature_a_entry"), Some(&ExternalKind::Func));
    assert_eq!(alpha.defined_func_count, 2); // feature_a_entry + alpha_private (no shared dup!)
    assert_eq!(alpha.data_payloads, vec![b"ALPHA_ONLY".to_vec()]);
    assert_eq!(alpha.active_elem_slots.len(), 1);
    assert!(alpha.imports.contains(&(SHARED_IMPORT_MODULE.into(), "__rune_shared_shared_util".into())));
    assert!(alpha.imports.contains(&(MAIN_IMPORT_MODULE.into(), "__stack_pointer".into())));

    let beta = inspect_module(&output.files[&beta_meta.file]);
    assert_eq!(beta.exports.get("feature_b_entry"), Some(&ExternalKind::Func));
    assert_eq!(beta.defined_func_count, 2); // feature_b_entry + beta_private (no shared dup!)
    assert_eq!(beta.data_payloads, vec![b"BETA_ONLY".to_vec()]);
    assert_eq!(beta.active_elem_slots.len(), 1);
    assert_ne!(alpha.active_elem_slots[0], beta.active_elem_slots[0]);
    assert!(beta.imports.contains(&(SHARED_IMPORT_MODULE.into(), "__rune_shared_shared_util".into())));
}

#[test]
fn unrelated_edit_to_chunk_b_preserves_chunk_a_bytes_and_filename() {
    let v1_wasm = build_fixture_wasm(&FixtureOptions::default());
    let v2_wasm = build_fixture_wasm(&FixtureOptions {
        beta_const: 999,
        beta_data: b"BETA_EDITED_LONGER_PAYLOAD".to_vec(),
        extra_beta_helper: true,
        ..Default::default()
    });

    let out1 = split_wasm_bytes(&v1_wasm, false).expect("split v1");
    let out2 = split_wasm_bytes(&v2_wasm, false).expect("split v2");

    let alpha1 = &out1.manifest.chunks[0];
    let alpha2 = &out2.manifest.chunks[0];
    let beta1 = &out1.manifest.chunks[1];
    let beta2 = &out2.manifest.chunks[1];

    // Chunk A's deterministic content-hashed filename and canonical WASM bytes stay byte-identical.
    assert_eq!(alpha1.file, alpha2.file);
    assert_eq!(
        strip_build_id_section(&out1.files[&alpha1.file]).unwrap(),
        strip_build_id_section(&out2.files[&alpha2.file]).unwrap(),
    );

    // Shared chunk also stays byte-identical.
    let shared1 = out1.manifest.shared.as_ref().unwrap();
    let shared2 = out2.manifest.shared.as_ref().unwrap();
    assert_eq!(shared1.file, shared2.file);
    assert_eq!(
        strip_build_id_section(&out1.files[&shared1.file]).unwrap(),
        strip_build_id_section(&out2.files[&shared2.file]).unwrap(),
    );

    // Chunk B changed, so its filename and overall build_id updated while staying coherent across all files.
    assert_ne!(beta1.file, beta2.file);
    assert_ne!(out1.manifest.build_id, out2.manifest.build_id);
    for bytes in out2.files.values() {
        assert_eq!(
            read_build_id(bytes).unwrap().as_deref(),
            Some(out2.manifest.build_id.as_str())
        );
    }
}

#[test]
fn pre_opt_to_finalize_manifest_round_trip_updates_hashes_files_and_build_id() {
    let tmp = TempDir::new("finalize");
    let input_path = tmp.path().join("app.wasm");
    let out_dir = tmp.path().join("dist");
    let fixture = build_fixture_wasm(&FixtureOptions::default());
    fs::write(&input_path, &fixture).unwrap();

    let pre = split_wasm_file(&input_path, &out_dir, true, None).expect("pre-opt split");
    assert_eq!(pre.main.brotli_bytes, None);
    assert!(pre.chunks.iter().all(|c| c.brotli_bytes.is_none()));

    let raw_json = fs::read_to_string(out_dir.join("split-manifest.json")).unwrap();
    assert_eq!(SplitManifest::from_json_str(&raw_json).unwrap(), pre);

    // Simulate `wasm-opt` modifying beta.wasm and stripping custom sections from main.wasm.
    let old_main = fs::read(out_dir.join(&pre.main.file)).unwrap();
    let stripped_main = strip_build_id_section(&old_main).unwrap();
    fs::write(out_dir.join(&pre.main.file), &stripped_main).unwrap();

    let old_beta_file = pre.chunks[1].file.clone();
    let mut opt_beta = strip_build_id_section(&fs::read(out_dir.join(&old_beta_file)).unwrap()).unwrap();
    write_custom_section("opt_sim", b"optimized", &mut opt_beta);
    Validator::new().validate_all(&opt_beta).unwrap();
    let expected_beta_file = chunk_filename("beta", &opt_beta);
    fs::write(out_dir.join(&old_beta_file), &opt_beta).unwrap();

    let fin = finalize_manifest_dir(&out_dir, None).expect("finalize manifest");
    assert_ne!(fin.build_id, pre.build_id);
    assert_eq!(fin.chunks[0].file, pre.chunks[0].file);
    assert_eq!(fin.chunks[1].file, expected_beta_file);
    assert!(!out_dir.join(&old_beta_file).exists(), "stale pre-opt chunk should be removed");
    assert!(out_dir.join(&expected_beta_file).exists());

    // Every finalized file on disk validates and carries the updated `rune_build_id`.
    let mut expected_files: BTreeSet<String> = BTreeSet::new();
    expected_files.insert(fin.main.file.clone());
    if let Some(s) = &fin.shared {
        expected_files.insert(s.file.clone());
    }
    for c in &fin.chunks {
        expected_files.insert(c.file.clone());
    }
    for file in &expected_files {
        let bytes = fs::read(out_dir.join(file)).unwrap();
        Validator::new().validate_all(&bytes).unwrap();
        assert_eq!(read_build_id(&bytes).unwrap().as_deref(), Some(fin.build_id.as_str()));
    }
    assert_eq!(fin.main.raw_bytes, fs::metadata(out_dir.join(&fin.main.file)).unwrap().len());

    // Re-running finalize_manifest_dir is idempotent.
    let fin2 = finalize_manifest_dir(&out_dir, None).expect("idempotent finalize");
    assert_eq!(fin2, fin);
}

#[test]
fn omits_shared_chunk_when_chunks_share_no_helpers_or_data() {
    let fixture = build_fixture_wasm(&FixtureOptions {
        include_shared: false,
        ..Default::default()
    });
    let output = split_wasm_bytes(&fixture, false).expect("split without shared");
    assert_eq!(output.manifest.shared, None);
    let json = output.manifest.to_json_string().unwrap();
    assert!(json.contains("\"shared\": null"));
    assert!(!output.manifest.chunks[0].imports.contains(&"shared".to_string()));
    assert!(!output.manifest.chunks[1].imports.contains(&"shared".to_string()));
}