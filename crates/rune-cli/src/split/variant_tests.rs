//! Unit tests for per-variant `--chunk-tag` splitting, manifest serialization, and finalization.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use wasmparser::{DefinedDataSymbol, RelocationEntry, RelocationType, SymbolFlags, Validator};

use crate::args::{Command, help_text, parse};
use crate::split::abi::{SPLIT_POINTS_SECTION, is_valid_build_id};
use crate::split::dense::DenseMap;
use crate::split::emit::{read_build_id, strip_build_id_section};
use crate::split::manifest::{
    SplitManifest, chunk_filename_with_tag, finalize_manifest_dir, finalize_manifest_dir_with_tag,
    format_chunk_filename, rename_if_changed, validate_chunk_tag,
};
use crate::split::patch::{
    DeferredFuncOffsetPatch, PatchMaps, apply_deferred_func_offsets, encode_uleb128_u32_padded5,
    patch_code_relocs, patch_data_relocs, read_uleb128_u32, write_custom_section, write_section,
    write_sleb128_i64, write_str, write_uleb128_u32,
};
use crate::split::reloc::{
    BodyReloc, DataReloc, LinkingSymbol, ParsedData, ParsedDataKind, parse_wasm_module,
};
use crate::split::{
    SPLIT_HELP, SplitArgs, SplitMode, split_wasm_bytes, split_wasm_bytes_with_tag,
    split_wasm_file_with_tag,
};

static VARIANT_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = VARIANT_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-split-variant-{tag}-{}-{id}",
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

fn push_body(
    sec_code: &mut Vec<u8>,
    relocs: &mut Vec<(u8, u32, u32, Option<i32>)>,
    body: &[u8],
    local_relocs: &[(u8, usize, u32, Option<i32>)],
) {
    write_uleb128_u32(body.len() as u32, sec_code);
    let base = sec_code.len();
    sec_code.extend_from_slice(body);
    for &(ty, off, sym, addend) in local_relocs {
        relocs.push((ty, (base + off) as u32, sym, addend));
    }
}

fn encode_reloc_section(target_ord: u32, entries: &[(u8, u32, u32, Option<i32>)]) -> Vec<u8> {
    let mut out = Vec::new();
    write_uleb128_u32(target_ord, &mut out);
    write_uleb128_u32(entries.len() as u32, &mut out);
    for &(ty, off, sym, addend) in entries {
        out.push(ty);
        write_uleb128_u32(off, &mut out);
        write_uleb128_u32(sym, &mut out);
        if let Some(a) = addend {
            write_sleb128_i64(a as i64, &mut out);
        }
    }
    out
}

/// Minimal valid `--emit-relocs` fixture with `main`, `shared`, `alpha`, and `beta`.
fn build_dual_variant_fixture() -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    let mut section_ord = 0u32;

    // Type 0: () -> i32
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm);
    section_ord += 1;

    // 4 defined funcs (0..=3), all type 0:
    //   0: main_entry    -> split_alpha() + split_beta()
    //   1: split_alpha   -> shared_helper() + 10
    //   2: split_beta    -> shared_helper() + 20
    //   3: shared_helper -> 7
    write_section(3, &[0x04, 0x00, 0x00, 0x00, 0x00], &mut wasm);
    section_ord += 1;

    // Table 0 (funcref, min 1) + Memory 0 (min 1)
    write_section(4, &[0x01, 0x70, 0x00, 0x01], &mut wasm);
    section_ord += 1;
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm);
    section_ord += 1;

    // Exports: main_entry (func 0), memory (mem 0), __indirect_function_table (table 0)
    let mut sec_exp = Vec::new();
    write_uleb128_u32(3, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x00]);
    write_str("memory", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x02, 0x00]);
    write_str("__indirect_function_table", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x01, 0x00]);
    write_section(7, &sec_exp, &mut wasm);
    section_ord += 1;

    // Code section
    let code_ord = section_ord;
    let mut sec_code = Vec::new();
    let mut code_relocs: Vec<(u8, u32, u32, Option<i32>)> = Vec::new();
    write_uleb128_u32(4, &mut sec_code);

    // Func 0: main_entry
    {
        let mut b = vec![0x00, 0x10];
        let o1 = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(1));
        b.push(0x10);
        let o2 = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(2));
        b.extend_from_slice(&[0x6A, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(0, o1, 1, None), (0, o2, 2, None)]);
    }
    // Func 1: split_alpha
    {
        let mut b = vec![0x00, 0x10];
        let o = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(3));
        b.extend_from_slice(&[0x41, 0x0A, 0x6A, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(0, o, 3, None)]);
    }
    // Func 2: split_beta
    {
        let mut b = vec![0x00, 0x10];
        let o = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(3));
        b.extend_from_slice(&[0x41, 0x14, 0x6A, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(0, o, 3, None)]);
    }
    // Func 3: shared_helper (> 64 B so tiny-leaf demotion keeps `shared` emitted)
    let mut sh = [0x01u8; 68];
    sh[0] = 0x00;
    sh[65..].copy_from_slice(&[0x41, 0x07, 0x0B]);
    push_body(&mut sec_code, &mut code_relocs, &sh, &[]);
    write_section(10, &sec_code, &mut wasm);

    // Linking symbol table (4 defined function symbols: 0..=3)
    let mut symtab = Vec::new();
    write_uleb128_u32(4, &mut symtab);
    for (idx, name) in [
        (0u32, "main_entry"),
        (1, "split_alpha"),
        (2, "split_beta"),
        (3, "shared_helper"),
    ] {
        symtab.push(0);
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(idx, &mut symtab);
        write_str(name, &mut symtab);
    }
    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8);
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(&symtab);
    write_custom_section("linking", &linking, &mut wasm);

    write_custom_section("reloc.CODE", &encode_reloc_section(code_ord, &code_relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\nsplit_beta\tbeta\n", &mut wasm);

    Validator::new().validate_all(&wasm).expect("valid dual variant fixture");
    wasm
}

#[test]
fn parse_split_supports_chunk_tag_and_validates_lowercase_ascii() {
    assert!(SPLIT_HELP.contains("--chunk-tag"));
    assert!(help_text(Some("split")).contains("--chunk-tag"));

    let tagged = parse(&svec(&[
        "rune",
        "split",
        "app.wasm",
        "--out-dir",
        "dist/web",
        "--pre-opt",
        "--chunk-tag",
        "webgl",
        "--manifest",
        "dist/split-manifest-webgl.json",
    ]))
    .unwrap();
    assert_eq!(
        tagged,
        Command::Split(SplitArgs {
            mode: SplitMode::SplitTagged {
                input: PathBuf::from("app.wasm"),
                out_dir: PathBuf::from("dist/web"),
                pre_opt: true,
                chunk_tag: "webgl".to_string(),
            },
            manifest: Some(PathBuf::from("dist/split-manifest-webgl.json")),
            stable_names: false,
        })
    );

    let fin_tagged = parse(&svec(&[
        "rune",
        "split",
        "--finalize-manifest",
        "dist/web",
        "--chunk-tag=webgl_2-alt",
    ]))
    .unwrap();
    assert_eq!(
        fin_tagged,
        Command::Split(SplitArgs {
            mode: SplitMode::FinalizeManifestTagged {
                dir: PathBuf::from("dist/web"),
                chunk_tag: "webgl_2-alt".to_string(),
            },
            manifest: None,
            stable_names: false,
        })
    );

    for good in ["a", "0", "webgl", "webgl2", "gpu_v2-beta"] {
        assert_eq!(validate_chunk_tag(good).unwrap(), good);
    }
    for bad in ["", "WebGL", "-webgl", "_webgl", "web.gl", "web/gl", "web gl", ".."] {
        assert!(validate_chunk_tag(bad).is_err(), "expected `{bad}` to be rejected");
        assert!(
            parse(&svec(&["rune", "split", "app.wasm", "--out-dir", "d", "--chunk-tag", bad]))
                .is_err(),
            "CLI must reject invalid --chunk-tag `{bad}`"
        );
    }
}

#[test]
fn split_wasm_bytes_with_tag_namespaces_chunk_files_build_id_and_omits_none_in_json() {
    let fixture = build_dual_variant_fixture();
    let untagged = split_wasm_bytes(&fixture, false).expect("untagged split");
    let untagged_explicit = split_wasm_bytes_with_tag(&fixture, false, None).expect("none tag");
    assert_eq!(untagged.manifest, untagged_explicit.manifest);
    assert_eq!(untagged.manifest.chunk_tag, None);

    let untagged_json = untagged.manifest.to_json_string().unwrap();
    assert!(
        !untagged_json.contains("\"chunk_tag\""),
        "untagged manifest JSON must omit chunk_tag for byte-identical compatibility"
    );
    assert_eq!(SplitManifest::from_json_str(&untagged_json).unwrap(), untagged.manifest);

    let webgl = split_wasm_bytes_with_tag(&fixture, false, Some("webgl")).expect("webgl split");
    assert_eq!(webgl.manifest.chunk_tag.as_deref(), Some("webgl"));
    assert!(is_valid_build_id(&webgl.manifest.build_id));
    assert_ne!(
        webgl.manifest.build_id, untagged.manifest.build_id,
        "chunk_tag must fold into build_id even for identical input bytes"
    );

    let webgl_json = webgl.manifest.to_json_string().unwrap();
    assert!(webgl_json.contains("\"chunk_tag\": \"webgl\""));
    assert_eq!(SplitManifest::from_json_str(&webgl_json).unwrap(), webgl.manifest);

    let shared = webgl.manifest.shared.as_ref().expect("shared chunk");
    assert!(shared.file.starts_with("shared.webgl."));
    assert!(shared.file.ends_with(".wasm"));
    assert_eq!(
        chunk_filename_with_tag("shared", &webgl.files[&shared.file], Some("webgl")),
        shared.file
    );

    for chunk in &webgl.manifest.chunks {
        let prefix = format!("{}.webgl.", chunk.name);
        assert!(chunk.file.starts_with(&prefix), "unexpected chunk file: {}", chunk.file);
        assert!(chunk.file.ends_with(".wasm"));
        assert_eq!(
            chunk_filename_with_tag(&chunk.name, &webgl.files[&chunk.file], Some("webgl")),
            chunk.file
        );
        Validator::new().validate_all(&webgl.files[&chunk.file]).unwrap();
    }
    assert_eq!(
        read_build_id(&webgl.files["main.wasm"]).unwrap().as_deref(),
        Some(webgl.manifest.build_id.as_str())
    );
}

#[test]
fn finalize_manifest_preserves_chunk_tag_and_rejects_mismatched_tag() {
    let tmp = TempDir::new("finalize-tag");
    let input_path = tmp.path().join("app.wasm");
    let out_dir = tmp.path().join("dist");
    fs::write(&input_path, build_dual_variant_fixture()).unwrap();

    let pre = split_wasm_file_with_tag(&input_path, &out_dir, true, None, Some("webgl"))
        .expect("pre-opt tagged split");
    assert_eq!(pre.chunk_tag.as_deref(), Some("webgl"));
    assert!(pre.shared.as_ref().unwrap().file.starts_with("shared.webgl."));
    assert!(pre.chunks.iter().all(|c| c.file.contains(".webgl.")));

    // Mismatched --chunk-tag on --finalize-manifest MUST be rejected.
    let err = finalize_manifest_dir_with_tag(&out_dir, None, Some("other")).unwrap_err();
    assert!(err.message.contains("--chunk-tag"));

    // Simulate wasm-opt stripping main.wasm and editing beta chunk bytes.
    let old_main = fs::read(out_dir.join(&pre.main.file)).unwrap();
    fs::write(out_dir.join(&pre.main.file), strip_build_id_section(&old_main).unwrap()).unwrap();
    let old_beta = pre.chunks.iter().find(|c| c.name == "beta").unwrap().file.clone();
    let mut opt_beta = fs::read(out_dir.join(&old_beta)).unwrap();
    write_custom_section("opt_sim", b"webgl-opt", &mut opt_beta);
    Validator::new().validate_all(&opt_beta).unwrap();
    let expected_beta = chunk_filename_with_tag("beta", &opt_beta, Some("webgl"));
    fs::write(out_dir.join(&old_beta), &opt_beta).unwrap();

    // Matching --chunk-tag finalizes and renames tagged chunk cleanly.
    let fin =
        finalize_manifest_dir_with_tag(&out_dir, None, Some("webgl")).expect("matching finalize");
    assert_eq!(fin.chunk_tag.as_deref(), Some("webgl"));
    assert_ne!(fin.build_id, pre.build_id);
    assert_eq!(fin.chunks.iter().find(|c| c.name == "beta").unwrap().file, expected_beta);
    assert!(out_dir.join(&expected_beta).is_file());
    assert!(!out_dir.join(&old_beta).exists());
    assert!(fin.shared.as_ref().unwrap().file.starts_with("shared.webgl."));
    assert_eq!(
        read_build_id(&fs::read(out_dir.join(&fin.main.file)).unwrap()).unwrap().as_deref(),
        Some(fin.build_id.as_str())
    );

    // Calling finalize_manifest_dir without --chunk-tag preserves the manifest's tag idempotently.
    assert_eq!(finalize_manifest_dir(&out_dir, None).expect("idempotent finalize"), fin);

    // Untagged manifest rejects --finalize-manifest with --chunk-tag.
    let plain_dir = tmp.path().join("plain");
    split_wasm_file_with_tag(&input_path, &plain_dir, true, None, None).expect("untagged split");
    let mismatch_err =
        finalize_manifest_dir_with_tag(&plain_dir, None, Some("webgl")).unwrap_err();
    assert!(mismatch_err.message.contains("--chunk-tag"));
}

#[test]
fn manifest_from_json_rejects_invalid_chunk_tag_values() {
    let fixture = build_dual_variant_fixture();
    let out = split_wasm_bytes_with_tag(&fixture, false, Some("webgl")).unwrap();
    let valid_json = out.manifest.to_json_string().unwrap();

    let upper_json = valid_json.replace("\"webgl\"", "\"WebGL\"");
    assert!(SplitManifest::from_json_str(&upper_json).is_err());

    let num_json = valid_json.replace("\"webgl\"", "123");
    assert!(SplitManifest::from_json_str(&num_json).is_err());
}

#[test]
fn patch_relocs_and_deferred_offsets_reject_overflow_and_oob() {
    let mut module = parse_wasm_module(&build_dual_variant_fixture()).unwrap();
    module.data_segments.push(ParsedData {
        kind: ParsedDataKind::Active {
            memory_index: 0,
            offset_expr: vec![0x41, 0x04, 0x0B],
            offset_const: Some(4),
        },
        data: vec![0u8; 8],
        range: 0..8,
        data_start_in_file: 0,
        relocs: Vec::new(),
    });
    let data_sym_idx = module.linking.symbols.len() as u32;
    module.linking.symbols.push(LinkingSymbol::Data {
        flags: SymbolFlags::empty(),
        name: "d0".to_string(),
        symbol: Some(DefinedDataSymbol { index: 0, offset: 4, size: 8 }),
    });

    let empty = DenseMap::new();
    let maps = PatchMaps {
        module_name: "main",
        type_map: &empty,
        func_map: &empty,
        global_map: &empty,
        table_slots: &empty,
    };

    let mut code_buf = [0u8; 6];
    let code_wrap = [BodyReloc {
        entry: RelocationEntry { ty: RelocationType::FunctionIndexLeb, offset: 0, index: 0, addend: 0 },
        body_offset: usize::MAX,
    }];
    assert!(patch_code_relocs(&module, &code_wrap, &maps, &mut code_buf).is_err());

    let code_oob = [BodyReloc {
        entry: RelocationEntry { ty: RelocationType::FunctionOffsetI32, offset: 0, index: 0, addend: 0 },
        body_offset: 3,
    }];
    assert!(patch_code_relocs(&module, &code_oob, &maps, &mut code_buf).is_err());

    let mut func_offsets = DenseMap::new();
    func_offsets.insert(0u32, 10u32);
    let mut data_buf = [0u8; 8];

    let bad_data_relocs = [
        DataReloc {
            entry: RelocationEntry { ty: RelocationType::FunctionOffsetI32, offset: 0, index: 0, addend: 0 },
            data_offset: usize::MAX,
        },
        DataReloc {
            entry: RelocationEntry { ty: RelocationType::FunctionOffsetI64, offset: 0, index: 0, addend: 0 },
            data_offset: 2,
        },
        DataReloc {
            entry: RelocationEntry { ty: RelocationType::FunctionOffsetI32, offset: 0, index: 0, addend: -11 },
            data_offset: 0,
        },
        DataReloc {
            entry: RelocationEntry {
                ty: RelocationType::FunctionOffsetI32,
                offset: 0,
                index: 0,
                addend: i64::from(u32::MAX),
            },
            data_offset: 0,
        },
        DataReloc {
            entry: RelocationEntry {
                ty: RelocationType::FunctionOffsetI64,
                offset: 0,
                index: 0,
                addend: i64::MAX,
            },
            data_offset: 0,
        },
        DataReloc {
            entry: RelocationEntry {
                ty: RelocationType::MemoryAddrI64,
                offset: 0,
                index: data_sym_idx,
                addend: i64::MAX,
            },
            data_offset: 0,
        },
    ];
    for reloc in bad_data_relocs {
        assert!(patch_data_relocs(&module, &[reloc], &maps, &func_offsets, &mut data_buf).is_err());
    }
    assert_eq!(data_buf, [0u8; 8]);

    let mut sec = [0u8; 8];
    let bad_patches = [
        (usize::MAX, DeferredFuncOffsetPatch { offset: 1, target_input_func: 0, addend: 0, is_64: false }),
        (0, DeferredFuncOffsetPatch { offset: usize::MAX, target_input_func: 0, addend: 0, is_64: false }),
        (4, DeferredFuncOffsetPatch { offset: 1, target_input_func: 0, addend: 0, is_64: false }),
        (1, DeferredFuncOffsetPatch { offset: 0, target_input_func: 0, addend: 0, is_64: true }),
        (0, DeferredFuncOffsetPatch { offset: 0, target_input_func: 0, addend: -11, is_64: true }),
        (0, DeferredFuncOffsetPatch { offset: 0, target_input_func: 0, addend: i64::MAX, is_64: true }),
        (
            0,
            DeferredFuncOffsetPatch {
                offset: 0,
                target_input_func: 0,
                addend: i64::from(u32::MAX),
                is_64: false,
            },
        ),
    ];
    for patch in bad_patches {
        assert!(apply_deferred_func_offsets(&mut sec, &[patch], &func_offsets, "main").is_err());
    }
    assert_eq!(sec, [0u8; 8]);

    let valid = (
        2,
        DeferredFuncOffsetPatch { offset: 2, target_input_func: 0, addend: -3, is_64: false },
    );
    apply_deferred_func_offsets(&mut sec, &[valid], &func_offsets, "main").unwrap();
    assert_eq!(&sec[4..8], &7u32.to_le_bytes());
}

fn build_deferred_func_offset_wasm(reloc_off: usize) -> Vec<u8> {
    // 5-byte locals header followed by `nop; nop; nop; i32.const 0; end`.
    let body = [0x02, 0x01, 0x7F, 0x01, 0x7E, 0x01, 0x01, 0x01, 0x41, 0x00, 0x0B];
    build_deferred_func_offset_wasm_with(&body, &[(8, reloc_off, 0, Some(0))])
}

fn build_deferred_func_offset_wasm_with(
    body: &[u8],
    local_relocs: &[(u8, usize, u32, Option<i32>)],
) -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    let mut section_ord = 0u32;

    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm);
    section_ord += 1;
    write_section(3, &[0x02, 0x00, 0x00], &mut wasm);
    section_ord += 1;
    write_section(4, &[0x01, 0x70, 0x00, 0x01], &mut wasm);
    section_ord += 1;
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm);
    section_ord += 1;

    let mut sec_exp = Vec::new();
    write_uleb128_u32(3, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x00]);
    write_str("memory", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x02, 0x00]);
    write_str("__indirect_function_table", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x01, 0x00]);
    write_section(7, &sec_exp, &mut wasm);
    section_ord += 1;

    let code_ord = section_ord;
    let mut sec_code = Vec::new();
    let mut code_relocs = Vec::new();
    write_uleb128_u32(2, &mut sec_code);
    push_body(&mut sec_code, &mut code_relocs, body, local_relocs);
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 0x01, 0x0B], &[]);
    write_section(10, &sec_code, &mut wasm);

    let mut symtab = Vec::new();
    write_uleb128_u32(2, &mut symtab);
    for (idx, name) in [(0u32, "main_entry"), (1, "split_alpha")] {
        symtab.push(0);
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(idx, &mut symtab);
        write_str(name, &mut symtab);
    }
    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8);
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(&symtab);
    write_custom_section("linking", &linking, &mut wasm);
    write_custom_section("reloc.CODE", &encode_reloc_section(code_ord, &code_relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);

    Validator::new().validate_all(&wasm).expect("valid deferred offset fixture");
    wasm
}

#[test]
fn emit_rejects_func_offset_in_locals_header_or_straddling_ops() {
    let locals_err = split_wasm_bytes(&build_deferred_func_offset_wasm(0), false).unwrap_err();
    assert!(locals_err.message.contains("locals header"), "unexpected: {}", locals_err.message);

    let straddle_err = split_wasm_bytes(&build_deferred_func_offset_wasm(5), false).unwrap_err();
    assert!(
        straddle_err.message.contains("single instruction"),
        "unexpected: {}",
        straddle_err.message
    );
}

#[test]
fn overlapping_unsorted_deferred_patches_keep_write_order() {
    // `f64.const 0.0` (opcode at 1, 8-byte payload at 2..10); `drop`; `i32.const 0`; `end`.
    let body = [0x00, 0x44, 0, 0, 0, 0, 0, 0, 0, 0, 0x1A, 0x41, 0x00, 0x0B];
    let (addend_hi, addend_lo) = (0x1122_3300i32, 0x5566_7700i32);
    // Reverse order: offset 4 (4..8) first, then offset 2 (2..6) overwrites bytes 4..6.
    let wasm = build_deferred_func_offset_wasm_with(
        &body,
        &[(8, 4, 0, Some(addend_hi)), (8, 2, 0, Some(addend_lo))],
    );
    let out = split_wasm_bytes(&wasm, false).unwrap();
    let parsed = parse_wasm_module(&out.files["main.wasm"]).unwrap();
    let emitted = &parsed.raw[parsed.bodies[0].body_range.clone()];
    // Code section starts with 1-byte func count (`1`) + 1-byte body length (`14`), so base = 2.
    let mut expected = [0u8; 8];
    expected[2..6].copy_from_slice(&(addend_hi as u32 + 2).to_le_bytes());
    expected[0..4].copy_from_slice(&(addend_lo as u32 + 2).to_le_bytes());
    assert_eq!(&emitted[2..10], &expected);

    let unsorted_locals = build_deferred_func_offset_wasm_with(
        &body,
        &[(8, 4, 0, Some(0)), (8, 0, 0, Some(0))],
    );
    let err = split_wasm_bytes(&unsorted_locals, false).unwrap_err();
    assert!(err.message.contains("locals header"), "unexpected: {}", err.message);
}

#[test]
fn format_chunk_filename_handles_short_and_utf8_hashes() {
    assert_eq!(format_chunk_filename("alpha", "", None), "alpha..wasm");
    assert_eq!(format_chunk_filename("alpha", "abc", Some("webgl")), "alpha.webgl.abc.wasm");
    assert_eq!(
        format_chunk_filename("alpha", "0123456789abcdef", None),
        "alpha.0123456789ab.wasm"
    );
    assert_eq!(
        format_chunk_filename("alpha", "0123456789a\u{00e9}bc", None),
        "alpha.0123456789a\u{00e9}.wasm"
    );
    assert_eq!(
        format_chunk_filename("alpha", "\u{00e9}\u{00e9}\u{00e9}", Some("wgpu")),
        "alpha.wgpu.\u{00e9}\u{00e9}\u{00e9}.wasm"
    );
    assert_eq!(format_chunk_filename("alpha", "🦀🦀🦀🦀", None), "alpha.🦀🦀🦀🦀.wasm");
}

#[test]
fn attach_relocs_rejects_unmapped_code_and_data_relocs() {
    fn build(
        with_sections: bool,
        code_relocs: Option<&[(u8, u32, u32, Option<i32>)]>,
        data_relocs: Option<&[(u8, u32, u32, Option<i32>)]>,
    ) -> Vec<u8> {
        let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        if with_sections {
            write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm);
            write_section(3, &[0x02, 0x00, 0x00], &mut wasm);
            write_section(5, &[0x01, 0x00, 0x01], &mut wasm);
            // count (0), body0 len (1), body0 (2..6), body1 len (6), body1 (7..11).
            write_section(
                10,
                &[0x02, 0x04, 0x00, 0x41, 0x00, 0x0B, 0x04, 0x00, 0x41, 0x01, 0x0B],
                &mut wasm,
            );
            // count (0), active mem0 i32.const 16 end len=4 (1..6), payload (6..10).
            write_section(11, &[0x01, 0x00, 0x41, 0x10, 0x0B, 0x04, 0, 0, 0, 0], &mut wasm);
        }
        if let Some(entries) = code_relocs {
            write_custom_section("reloc.CODE", &encode_reloc_section(3, entries), &mut wasm);
        }
        if let Some(entries) = data_relocs {
            write_custom_section("reloc.DATA", &encode_reloc_section(4, entries), &mut wasm);
        }
        Validator::new().validate_all(&wasm).expect("valid reloc fixture");
        wasm
    }

    parse_wasm_module(&build(true, Some(&[(8, 2, 0, Some(0))]), Some(&[(2, 6, 0, None)])))
        .expect("in-bounds relocs");
    parse_wasm_module(&build(false, Some(&[]), Some(&[]))).expect("empty relocs without sections");

    for off in [0u32, 1, 6, 11, 100] {
        let err = parse_wasm_module(&build(true, Some(&[(8, off, 0, Some(0))]), None)).unwrap_err();
        assert!(
            err.message.contains("outside any function body"),
            "code off {off}: {}",
            err.message
        );
    }
    assert!(parse_wasm_module(&build(true, Some(&[(8, u32::MAX, 0, Some(0))]), None)).is_err());

    for off in [0u32, 1, 3, 5, 10, 100] {
        let err = parse_wasm_module(&build(true, None, Some(&[(2, off, 0, None)]))).unwrap_err();
        assert!(
            err.message.contains("outside any data segment payload"),
            "data off {off}: {}",
            err.message
        );
    }
    assert!(parse_wasm_module(&build(true, None, Some(&[(2, u32::MAX, 0, None)]))).is_err());

    let no_code = parse_wasm_module(&build(false, Some(&[(8, 0, 0, Some(0))]), None)).unwrap_err();
    assert!(no_code.message.contains("outside any function body"), "{}", no_code.message);
    let no_data = parse_wasm_module(&build(false, None, Some(&[(2, 0, 0, None)]))).unwrap_err();
    assert!(no_data.message.contains("outside any data segment payload"), "{}", no_data.message);
}

#[test]
fn manifest_from_json_rejects_drive_relative_and_control_char_filenames() {
    let fixture = build_dual_variant_fixture();
    let out = split_wasm_bytes(&fixture, false).unwrap();
    let valid_json = out.manifest.to_json_string().unwrap();
    let shared_file = out.manifest.shared.as_ref().unwrap().file.clone();
    let chunk_file = out.manifest.chunks[0].file.clone();

    let bad_names = [
        ("drive-relative", r#""C:outside.wasm""#),
        ("ads-colon", r#""stream:data.wasm""#),
        ("nul-byte", r#""bad\u0000.wasm""#),
        ("newline", r#""bad\n.wasm""#),
        ("del", r#""bad\u007f.wasm""#),
        ("c1-control", r#""bad\u0085.wasm""#),
        ("slash", r#""sub/bad.wasm""#),
        ("backslash", r#""sub\\bad.wasm""#),
        ("parent", r#""..\\bad.wasm""#),
        ("dotdot-inline", r#""a..b.wasm""#),
        ("dotdot", r#""..""#),
        ("dot", r#"".""#),
        ("empty", r#""""#),
    ];

    for (label, json_lit) in bad_names {
        for (field, needle) in [
            ("main", r#""main.wasm""#.to_string()),
            ("shared", format!("\"{shared_file}\"")),
            ("chunk", format!("\"{chunk_file}\"")),
        ] {
            let mutated = valid_json.replacen(&needle, json_lit, 1);
            assert_ne!(mutated, valid_json, "expected {field} placeholder for {label}");
            let err = SplitManifest::from_json_str(&mutated).unwrap_err();
            assert!(err.message.contains("unsafe filename"), "{field} {label}: {}", err.message);
        }
    }
}

#[test]
fn rename_if_changed_preserves_contents_on_case_only_rename_and_updates_casing() {
    let tmp = TempDir::new("case-rename");
    let dir = tmp.path();
    let payload = b"\x00asm\x01\x00\x00\x00case-only-payload";

    fs::write(dir.join("Alpha.ABCDEF012345.wasm"), payload).unwrap();
    rename_if_changed(dir, "Alpha.ABCDEF012345.wasm", "alpha.abcdef012345.wasm")
        .expect("case-only rename should succeed without deleting source");
    assert_eq!(fs::read(dir.join("alpha.abcdef012345.wasm")).unwrap(), payload);

    let entries: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["alpha.abcdef012345.wasm".to_string()]);

    // Identical name is a no-op that preserves file bytes.
    rename_if_changed(dir, "alpha.abcdef012345.wasm", "alpha.abcdef012345.wasm").unwrap();
    assert_eq!(fs::read(dir.join("alpha.abcdef012345.wasm")).unwrap(), payload);

    // Non-case-only replacement swaps contents and leaves only the destination entry.
    let updated = b"\x00asm\x01\x00\x00\x00replaced-payload";
    fs::write(dir.join("alpha.999999999999.wasm"), updated).unwrap();
    rename_if_changed(dir, "alpha.999999999999.wasm", "alpha.abcdef012345.wasm")
        .expect("distinct-name replacement should succeed");
    assert_eq!(fs::read(dir.join("alpha.abcdef012345.wasm")).unwrap(), updated);

    let entries_after: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries_after, vec!["alpha.abcdef012345.wasm".to_string()]);

    // Missing source fails without removing an existing destination file.
    assert!(rename_if_changed(dir, "missing.wasm", "alpha.abcdef012345.wasm").is_err());
    assert_eq!(fs::read(dir.join("alpha.abcdef012345.wasm")).unwrap(), updated);

    // Non-ASCII uppercase-to-lowercase rename preserves bytes and updates casing.
    let unicode_dir = dir.join("unicode");
    fs::create_dir_all(&unicode_dir).unwrap();
    fs::write(unicode_dir.join("CAF\u{00c9}.wasm"), payload).unwrap();
    rename_if_changed(&unicode_dir, "CAF\u{00c9}.wasm", "caf\u{00e9}.wasm")
        .expect("unicode case-only rename should succeed");
    assert_eq!(fs::read(unicode_dir.join("caf\u{00e9}.wasm")).unwrap(), payload);
    let unicode_entries: Vec<String> = fs::read_dir(&unicode_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(unicode_entries.len(), 1);
    assert!(unicode_entries[0].starts_with("caf"), "unexpected casing: {unicode_entries:?}");

    // Titlecase/multi-char Unicode case-only rename (`ᾀ` -> `ᾈ`) preserves bytes and casing.
    let title_dir = dir.join("titlecase");
    fs::create_dir_all(&title_dir).unwrap();
    fs::write(title_dir.join("\u{1f80}.wasm"), payload).unwrap();
    rename_if_changed(&title_dir, "\u{1f80}.wasm", "\u{1f88}.wasm")
        .expect("titlecase Unicode rename should succeed");
    assert_eq!(fs::read(title_dir.join("\u{1f88}.wasm")).unwrap(), payload);
    let title_entries: Vec<String> = fs::read_dir(&title_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(title_entries.len(), 1);
    assert_ne!(title_entries[0], "\u{1f80}.wasm", "unexpected casing: {title_entries:?}");

    // On case-sensitive filesystems, a case-variant source still replaces a distinct target.
    let pair_dir = dir.join("pair");
    fs::create_dir_all(&pair_dir).unwrap();
    fs::write(pair_dir.join("Beta.wasm"), b"old").unwrap();
    let is_case_sensitive =
        fs::OpenOptions::new().write(true).create_new(true).open(pair_dir.join("beta.wasm")).is_ok();
    if is_case_sensitive {
        fs::write(pair_dir.join("Beta.wasm"), b"new").unwrap();
        rename_if_changed(&pair_dir, "Beta.wasm", "beta.wasm").unwrap();
        assert_eq!(fs::read(pair_dir.join("beta.wasm")).unwrap(), b"new");
        assert!(!pair_dir.join("Beta.wasm").exists());
    }
}

#[cfg(unix)]
#[test]
fn rename_if_changed_preserves_both_posix_hard_links() {
    let tmp = TempDir::new("hard-link-rename");
    let dir = tmp.path();
    let payload = b"\x00asm\x01\x00\x00\x00hard-link-payload";
    let src = dir.join("Alpha.wasm");
    let case_dst = dir.join("alpha.wasm");
    fs::write(&src, payload).unwrap();

    let dst_name = match fs::hard_link(&src, &case_dst) {
        Ok(()) => "alpha.wasm",
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            fs::hard_link(&src, dir.join("beta.wasm")).unwrap();
            "beta.wasm"
        }
        Err(err) => panic!("unexpected hard_link error: {err}"),
    };
    let dst = dir.join(dst_name);

    rename_if_changed(dir, "Alpha.wasm", dst_name)
        .expect("renaming a hard link onto its sibling link should succeed");
    assert_eq!(fs::read(&src).unwrap(), payload);
    assert_eq!(fs::read(&dst).unwrap(), payload);
    let mut entries: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, vec!["Alpha.wasm".to_string(), dst_name.to_string()]);
}

#[test]
fn read_uleb128_u32_accepts_u32_max_and_rejects_fifth_byte_overflow() {
    assert_eq!(read_uleb128_u32(&[0x00], 0).unwrap(), (0, 1));
    assert_eq!(read_uleb128_u32(&[0x80, 0x80, 0x80, 0x80, 0x00], 0).unwrap(), (0, 5));
    assert_eq!(read_uleb128_u32(&encode_uleb128_u32_padded5(u32::MAX), 0).unwrap(), (u32::MAX, 5));
    assert_eq!(read_uleb128_u32(&[0xFF, 0xFF, 0xFF, 0xFF, 0x0F], 0).unwrap(), (u32::MAX, 5));
    assert_eq!(
        read_uleb128_u32(&[0xAA, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F, 0xBB], 1).unwrap(),
        (u32::MAX, 6)
    );

    for overflow in [
        [0x80, 0x80, 0x80, 0x80, 0x10].as_slice(),
        [0xFF, 0xFF, 0xFF, 0xFF, 0x10].as_slice(),
        [0xFF, 0xFF, 0xFF, 0xFF, 0x7F].as_slice(),
        [0x80, 0x80, 0x80, 0x80, 0x80, 0x00].as_slice(),
    ] {
        let err = read_uleb128_u32(overflow, 0).unwrap_err();
        assert!(
            err.message.contains("overflow"),
            "expected overflow for {overflow:02X?}, got: {}",
            err.message
        );
    }

    let wasm_overflow_sec = [
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, // WASM header
        0x00, // custom section id
        0x80, 0x80, 0x80, 0x80, 0x10, // section length = 2^32 (overflow)
    ];
    let err = strip_build_id_section(&wasm_overflow_sec).unwrap_err();
    assert!(err.message.contains("overflow"), "unexpected error: {}", err.message);
}