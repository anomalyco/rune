//! Unit and end-to-end tests for `rune split` using synthesized `--emit-relocs` WASM binaries.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use wasmparser::{ExternalKind, Operator, Parser, Payload, Validator};

use crate::args::{Command, help_text, is_builtin_topic, parse, render_list_with_dirs};
use crate::external::is_builtin_command;
use crate::split::abi::{
    MAIN_IMPORT_MODULE, SHARED_IMPORT_MODULE, SPLIT_POINTS_SECTION, is_valid_blake3_hex,
    is_valid_build_id, parse_split_point_sections, parse_split_points,
};
use crate::split::emit::{read_build_id, strip_build_id_section};
use crate::split::bridge::encode_ranked_export_name;
use crate::split::manifest::{SplitManifest, chunk_filename, chunk_hash_hex, finalize_manifest_dir};
use crate::split::patch::{
    encode_sleb128_i32_padded5, encode_uleb128_u32_padded5, write_custom_section, write_section,
    write_sleb128_i64, write_str, write_uleb128_u32,
};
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
    beta_calls_host_import: bool,
    include_shared_func: bool,
    include_shared_data_direct: bool,
    include_relocs: bool,
    split_point_sections: Vec<String>,
    wbg_unstable_payload: Option<Vec<u8>>,
}

impl Default for FixtureOptions {
    fn default() -> Self {
        Self {
            beta_const: 202,
            beta_data: b"BETA_ONLY".to_vec(),
            extra_beta_helper: false,
            beta_calls_host_import: false,
            include_shared_func: true,
            include_shared_data_direct: false,
            include_relocs: true,
            split_point_sections: vec!["feature_a_entry\talpha\nfeature_b_entry\tbeta\n".into()],
            wbg_unstable_payload: Some(b"WBG_UNSTABLE_METADATA_V1".to_vec()),
        }
    }
}

/// Synthesizes a valid WebAssembly binary with LLVM `--emit-relocs` (`linking`, `reloc.CODE`,
/// `reloc.DATA`), 5-byte padded LEB128 relocations, non-zero addends, `R_WASM_TYPE_INDEX_LEB`,
/// `call_indirect` table callback + data reachability, and `.rune_split_points` section(s).
fn build_fixture_wasm(opts: &FixtureOptions) -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    let mut section_ord = 0u32;

    // Type 0: () -> i32
    // Type 1: (i32) -> i32
    // Type 2: (i64) -> i64       (unused placeholder so Type 3 genuinely remaps -> 2 in main & alpha!)
    // Type 3: (i32, i32) -> i32  (used via call_indirect + R_WASM_TYPE_INDEX_LEB in main & alpha)
    let mut sec_type = Vec::new();
    write_uleb128_u32(4, &mut sec_type);
    sec_type.extend_from_slice(&[0x60, 0x00, 0x01, 0x7F]);
    sec_type.extend_from_slice(&[0x60, 0x01, 0x7F, 0x01, 0x7F]);
    sec_type.extend_from_slice(&[0x60, 0x01, 0x7E, 0x01, 0x7E]);
    sec_type.extend_from_slice(&[0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F]);
    write_section(1, &sec_type, &mut wasm);
    section_ord += 1;

    // Imports: func 0 = wbg::__wbg_log (type 1), func 1 = ./snippets/app/inline0.js::js_helper (type 0)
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
    // 10: table_cb (i32, i32) -> i32  (only reachable via table slot 1 + call_indirect type 3!)
    // [optional 11: beta_extra () -> i32]
    let mut def_types = vec![0u32, 1, 0, 0, 0, 0, 0, 0, 3];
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

    // Table 0: funcref initial=2 (slot 1 holds table_cb = func 10)
    write_section(4, &[0x01, 0x70, 0x00, 0x02], &mut wasm);
    section_ord += 1;

    // Memory 0: initial=1 page
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm);
    section_ord += 1;

    // Global 0: __stack_pointer (mut i32 = 65536)
    let mut sec_glob = Vec::new();
    write_uleb128_u32(1, &mut sec_glob);
    sec_glob.extend_from_slice(&[0x7F, 0x01, 0x41]);
    write_sleb128_i64(65536, &mut sec_glob);
    sec_glob.push(0x0B);
    write_section(6, &sec_glob, &mut wasm);
    section_ord += 1;

    // Exports: main_entry -> func 2, memory -> mem 0
    let mut sec_exp = Vec::new();
    write_uleb128_u32(2, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x02]);
    write_str("memory", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x02, 0x00]);
    write_section(7, &sec_exp, &mut wasm);
    section_ord += 1;

    // Element section: active table 0, slot 1 = func 10 (table_cb)
    write_section(9, &[0x01, 0x00, 0x41, 0x01, 0x0B, 0x01, 0x0A], &mut wasm);
    section_ord += 1;

    // Code section with genuine 5-byte padded LEB128 relocations & non-zero addends.
    let code_section_ord = section_ord;
    let mut sec_code = Vec::new();
    write_uleb128_u32(def_types.len() as u32, &mut sec_code);

    // Linking symbol indices: 0..2+def_types.len() are funcs; then 5 data syms; then global 0.
    let data_sym_base = 2 + def_types.len() as u32;
    let sym_main_data = data_sym_base;
    let sym_alpha_data = data_sym_base + 1;
    let sym_beta_data = data_sym_base + 2;
    let sym_shared_data = data_sym_base + 3;
    let sym_table_cb_data = data_sym_base + 4;
    let sym_stack_ptr = data_sym_base + 5;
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

    // Func 2: main_entry -> js_helper() + main_helper(load(1024)) + call_indirect(type 2, slot 1) + feature_a_entry() + feature_b_entry()
    {
        let mut b = vec![0x00];
        b.extend_from_slice(&[0x10, 0x01]); // call 1 (js_helper)
        let data_off = b.len() + 1;
        b.push(0x41);
        b.extend_from_slice(&encode_sleb128_i32_padded5(1024)); // MemoryAddrSleb main_data + 0
        b.extend_from_slice(&[0x28, 0x02, 0x00]);
        let call_helper_off = b.len() + 1;
        b.push(0x10);
        b.extend_from_slice(&encode_uleb128_u32_padded5(3)); // FunctionIndexLeb main_helper
        b.push(0x6A);
        // Indirect call via table slot 1 (table_cb: (i32, i32) -> i32) using R_WASM_TABLE_INDEX_SLEB + R_WASM_TYPE_INDEX_LEB!
        b.extend_from_slice(&[0x41, 0x05, 0x41, 0x06]); // args (5, 6)
        let tbl_slot_off = b.len() + 1;
        b.push(0x41);
        b.extend_from_slice(&encode_sleb128_i32_padded5(1)); // TableIndexSleb table_cb (sym 10)
        let ci_type_off = b.len() + 1;
        b.push(0x11);
        b.extend_from_slice(&encode_uleb128_u32_padded5(3)); // TypeIndexLeb type 3 (remaps -> 2!)
        b.push(0x00); // table 0
        b.push(0x6A);
        let call_a_off = b.len() + 1;
        b.push(0x10);
        b.extend_from_slice(&encode_uleb128_u32_padded5(4)); // FunctionIndexLeb feature_a_entry
        b.push(0x6A);
        let call_b_off = b.len() + 1;
        b.push(0x10);
        b.extend_from_slice(&encode_uleb128_u32_padded5(6)); // FunctionIndexLeb feature_b_entry
        b.push(0x6A);
        b.push(0x0B);
        push_body(
            &mut sec_code,
            &mut code_relocs,
            &b,
            &[
                (4, data_off, sym_main_data, Some(0)),       // MemoryAddrSleb
                (0, call_helper_off, 3, None),               // FunctionIndexLeb
                (1, tbl_slot_off, 10, None),                 // TableIndexSleb (table_cb)
                (6, ci_type_off, 3, None),                   // TypeIndexLeb (WASM type 3 -> remaps to 2!)
                (0, call_a_off, 4, None),                    // FunctionIndexLeb (feature_a_entry)
                (0, call_b_off, 6, None),                    // FunctionIndexLeb (feature_b_entry)
            ],
        );
    }
    // Func 3: main_helper(x) -> wbg_log(x + global.get 0)
    {
        let mut b = vec![0x00, 0x20, 0x00];
        let g_off = b.len() + 1;
        b.push(0x23);
        b.extend_from_slice(&encode_uleb128_u32_padded5(0)); // GlobalIndexLeb __stack_pointer
        b.extend_from_slice(&[0x6A, 0x10, 0x00, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(7, g_off, sym_stack_ptr, None)]);
    }
    // Func 4: feature_a_entry() -> alpha_private() + main_helper(load(alpha_data + 4)) + call_indirect(type 2) + shared
    {
        let mut b = vec![0x00];
        let mut local_relocs: Vec<(u8, usize, u32, Option<i32>)> = Vec::new();
        let call_priv_off = b.len() + 1;
        b.push(0x10);
        b.extend_from_slice(&encode_uleb128_u32_padded5(5)); // FunctionIndexLeb alpha_private
        local_relocs.push((0, call_priv_off, 5, None));

        // Non-zero addend +4 on MemoryAddrSleb (2048 + 4 = 2052)!
        let data_off = b.len() + 1;
        b.push(0x41);
        b.extend_from_slice(&encode_sleb128_i32_padded5(2048)); // intentionally un-added placeholder; patched to 2052!
        local_relocs.push((4, data_off, sym_alpha_data, Some(4)));
        b.extend_from_slice(&[0x28, 0x02, 0x00]);
        let call_mh_off = b.len() + 1;
        b.push(0x10);
        b.extend_from_slice(&encode_uleb128_u32_padded5(3)); // FunctionIndexLeb main_helper
        local_relocs.push((0, call_mh_off, 3, None));
        b.push(0x6A);

        // `call_indirect` with TypeIndexLeb (input type 3 -> remapped to output type 2 in alpha!)
        b.extend_from_slice(&[0x41, 0x01, 0x41, 0x02, 0x41, 0x01]);
        let ci_ty_off = b.len() + 1;
        b.push(0x11);
        b.extend_from_slice(&encode_uleb128_u32_padded5(3)); // TypeIndexLeb -> input type 3
        b.push(0x00);
        local_relocs.push((6, ci_ty_off, 3, None));
        b.push(0x6A);

        if opts.include_shared_func {
            let call_sh_off = b.len() + 1;
            b.push(0x10);
            b.extend_from_slice(&encode_uleb128_u32_padded5(8)); // FunctionIndexLeb shared_util
            local_relocs.push((0, call_sh_off, 8, None));
            b.push(0x6A);
        }
        if opts.include_shared_data_direct {
            let sd_off = b.len() + 1;
            b.push(0x41);
            b.extend_from_slice(&encode_sleb128_i32_padded5(4096));
            local_relocs.push((4, sd_off, sym_shared_data, Some(0)));
            b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A]);
        }
        b.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &b, &local_relocs);
    }
    // Func 5: alpha_private() -> global.get 0 + 101 (with 5-byte GlobalIndexLeb)
    {
        let mut b = vec![0x00];
        let g_off = b.len() + 1;
        b.push(0x23);
        b.extend_from_slice(&encode_uleb128_u32_padded5(0));
        b.push(0x41);
        write_sleb128_i64(101, &mut b);
        b.extend_from_slice(&[0x6A, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(7, g_off, sym_stack_ptr, None)]);
    }
    // Func 6: feature_b_entry() -> beta_private() + load(beta_data) + shared
    {
        let mut b = vec![0x00];
        let mut local_relocs: Vec<(u8, usize, u32, Option<i32>)> = Vec::new();
        b.extend_from_slice(&[0x10, 0x07]);
        let data_off = b.len() + 1;
        b.push(0x41);
        b.extend_from_slice(&encode_sleb128_i32_padded5(3072));
        local_relocs.push((4, data_off, sym_beta_data, Some(0)));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A]);
        if opts.include_shared_func {
            let call_sh_off = b.len() + 1;
            b.push(0x10);
            b.extend_from_slice(&encode_uleb128_u32_padded5(8));
            local_relocs.push((0, call_sh_off, 8, None));
            b.push(0x6A);
        }
        if opts.include_shared_data_direct {
            let sd_off = b.len() + 1;
            b.push(0x41);
            b.extend_from_slice(&encode_sleb128_i32_padded5(4096));
            local_relocs.push((4, sd_off, sym_shared_data, Some(0)));
            b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A]);
        }
        b.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &b, &local_relocs);
    }
    // Func 7: beta_private() -> beta_const [+ wbg_log(1)] [+ beta_extra()]
    {
        let mut b = vec![0x00, 0x41];
        write_sleb128_i64(opts.beta_const as i64, &mut b);
        let mut local_relocs = Vec::new();
        if opts.beta_calls_host_import {
            b.extend_from_slice(&[0x41, 0x01]);
            let call_host_off = b.len() + 1;
            b.push(0x10);
            b.extend_from_slice(&encode_uleb128_u32_padded5(0)); // FunctionIndexLeb __wbg_log (host import 0)
            local_relocs.push((0u8, call_host_off, 0u32, None));
            b.push(0x6A);
        }
        if opts.extra_beta_helper {
            b.extend_from_slice(&[0x10, 0x0B, 0x6A]);
        }
        b.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &b, &local_relocs);
    }
    // Func 8: shared_util() -> shared_leaf() + load(shared_data)
    {
        let mut b = vec![0x00, 0x10, 0x09];
        let data_off = b.len() + 1;
        b.push(0x41);
        b.extend_from_slice(&encode_sleb128_i32_padded5(4096));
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
    // Func 10: table_cb(a, b) -> a + b + load(table_cb_data = 5120)
    {
        let mut b = vec![0x00, 0x20, 0x00, 0x20, 0x01, 0x6A];
        let data_off = b.len() + 1;
        b.push(0x41);
        b.extend_from_slice(&encode_sleb128_i32_padded5(5120));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A, 0x0B]);
        push_body(
            &mut sec_code,
            &mut code_relocs,
            &b,
            &[(4, data_off, sym_table_cb_data, Some(0))],
        );
    }
    if opts.extra_beta_helper {
        let mut b = vec![0x00, 0x41];
        write_sleb128_i64(333, &mut b);
        b.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &b, &[]);
    }
    write_section(10, &sec_code, &mut wasm);
    section_ord += 1;

    // Data section: 5 active segments on memory 0.
    // main_data starts with 8 placeholder bytes patched via `reloc.DATA`!
    let data_section_ord = section_ord;
    let mut main_data_bytes = vec![0u8; 8];
    main_data_bytes.extend_from_slice(b"MAIN_DATA");
    let data_defs: [(i64, &[u8]); 5] = [
        (1024, &main_data_bytes),
        (2048, b"ALPHA_ONLY__"),
        (3072, &opts.beta_data),
        (4096, b"SHARED_BOTH_"),
        (5120, b"TABLE_CB_DATA"),
    ];
    let mut sec_data = Vec::new();
    let mut data_relocs: Vec<(u8, u32, u32, Option<i32>)> = Vec::new();
    write_uleb128_u32(data_defs.len() as u32, &mut sec_data);
    for (idx, (addr, payload)) in data_defs.iter().enumerate() {
        sec_data.push(0x00);
        sec_data.push(0x41);
        write_sleb128_i64(*addr, &mut sec_data);
        sec_data.push(0x0B);
        write_uleb128_u32(payload.len() as u32, &mut sec_data);
        let payload_start = sec_data.len();
        sec_data.extend_from_slice(payload);
        if idx == 0 {
            // Bytes 0..4: R_WASM_TABLE_INDEX_I32 (ty=2) -> table_cb (sym 10 -> slot 1)
            data_relocs.push((2, payload_start as u32, 10, None));
            // Bytes 4..8: R_WASM_MEMORY_ADDR_I32 (ty=5) -> main_data + 8 (= 1032)
            data_relocs.push((5, (payload_start + 4) as u32, sym_main_data, Some(8)));
        }
    }
    write_section(11, &sec_data, &mut wasm);

    if opts.include_relocs {
        let mut symtab = Vec::new();
        let total_syms = data_sym_base + 5 + 1;
        write_uleb128_u32(total_syms, &mut symtab);
        for (idx, name) in [(0u32, "__wbg_log"), (1, "js_helper")] {
            symtab.push(0);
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
            "table_cb",
        ];
        if opts.extra_beta_helper {
            def_names.push("beta_extra");
        }
        for (i, name) in def_names.iter().enumerate() {
            symtab.push(0);
            write_uleb128_u32(0, &mut symtab);
            write_uleb128_u32(2 + i as u32, &mut symtab);
            write_str(name, &mut symtab);
        }
        for (seg_idx, (name, (_, payload))) in [
            "main_data",
            "alpha_data",
            "beta_data",
            "shared_data",
            "table_cb_data",
        ]
        .iter()
        .zip(data_defs.iter())
        .enumerate()
        {
            symtab.push(1);
            write_uleb128_u32(0, &mut symtab);
            write_str(name, &mut symtab);
            write_uleb128_u32(seg_idx as u32, &mut symtab);
            write_uleb128_u32(0, &mut symtab);
            write_uleb128_u32(payload.len() as u32, &mut symtab);
        }
        symtab.push(2);
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(0, &mut symtab);
        write_str("__stack_pointer", &mut symtab);

        let mut linking = Vec::new();
        write_uleb128_u32(2, &mut linking);
        linking.push(8);
        write_uleb128_u32(symtab.len() as u32, &mut linking);
        linking.extend_from_slice(&symtab);
        write_custom_section("linking", &linking, &mut wasm);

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

        let mut reloc_data = Vec::new();
        write_uleb128_u32(data_section_ord, &mut reloc_data);
        write_uleb128_u32(data_relocs.len() as u32, &mut reloc_data);
        for (ty, off, sym, addend) in &data_relocs {
            reloc_data.push(*ty);
            write_uleb128_u32(*off, &mut reloc_data);
            write_uleb128_u32(*sym, &mut reloc_data);
            if let Some(a) = addend {
                write_sleb128_i64(*a as i64, &mut reloc_data);
            }
        }
        write_custom_section("reloc.DATA", &reloc_data, &mut wasm);
    }

    if let Some(payload) = &opts.wbg_unstable_payload {
        write_custom_section("__wasm_bindgen_unstable", payload, &mut wasm);
    }
    for text in &opts.split_point_sections {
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
    /// `(value, raw_instruction_byte_len)` for every `I32Const` across code bodies.
    i32_consts: Vec<(i32, usize)>,
    /// `(type_index, raw_instruction_byte_len)` for every `CallIndirect` across code bodies.
    call_indirects: Vec<(u32, usize)>,
    /// `(func_index, raw_instruction_byte_len)` for every `Call` across code bodies.
    calls: Vec<(u32, usize)>,
    custom_sections: BTreeMap<String, Vec<u8>>,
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
    let mut i32_consts = Vec::new();
    let mut call_indirects = Vec::new();
    let mut calls = Vec::new();
    let mut custom_sections = BTreeMap::new();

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
                let body_end = body.range().end;
                let ops: Vec<_> = body
                    .get_operators_reader()
                    .expect("ops")
                    .into_iter_with_offsets()
                    .map(|r| r.expect("op"))
                    .collect();
                for idx in 0..ops.len() {
                    let (op, start) = &ops[idx];
                    let end = ops.get(idx + 1).map(|(_, n)| *n).unwrap_or(body_end);
                    let len = end - start;
                    match op {
                        Operator::I32Const { value } => i32_consts.push((*value, len)),
                        Operator::Call { function_index } => calls.push((*function_index, len)),
                        Operator::CallIndirect { type_index, .. } => {
                            has_call_indirect = true;
                            call_indirects.push((*type_index, len));
                        }
                        _ => {}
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
            Payload::CustomSection(c) => {
                custom_sections.insert(c.name().to_string(), c.data().to_vec());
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
        i32_consts,
        call_indirects,
        calls,
        custom_sections,
    }
}

#[test]
fn cli_parses_split_and_finalize_manifest_flags_and_help() {
    assert!(is_builtin_topic("split"));
    assert!(is_builtin_command("split"));
    assert!(help_text(Some("split")).contains("rune split <input.wasm>"));
    assert!(render_list_with_dirs(&[]).contains("split"));

    let parsed = parse(&svec(&[
        "rune", "split", "app.wasm", "--out-dir", "dist/web", "--pre-opt", "--manifest", "dist/custom.json",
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
            stable_names: false,
        })
    );

    let fin = parse(&svec(&["rune", "split", "--finalize-manifest", "dist/web"])).unwrap();
    assert_eq!(
        fin,
        Command::Split(SplitArgs {
            mode: SplitMode::FinalizeManifest { dir: PathBuf::from("dist/web") },
            manifest: None,
            stable_names: false,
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
fn abi_merges_multiple_split_points_sections_and_rejects_conflicts_or_missing_relocs() {
    assert!(parse_split_points(b"").is_err());
    assert!(parse_split_points(b"no_tab_here\n").is_err());
    assert!(parse_split_points(b"sym\tchunk\textra\n").is_err());
    assert!(parse_split_points(b"sym\tmain\n").is_err());
    assert!(parse_split_points(b"sym\tshared\n").is_err());
    assert!(parse_split_points(b"sym\tBadSlug\n").is_err());
    assert!(parse_split_points(b"dup\ta\ndup\tb\n").is_err());

    // Multiple `.rune_split_points` sections merge cleanly when symbols are unique.
    let merged = parse_split_point_sections(&[b"feature_a_entry\talpha\n", b"feature_b_entry\tbeta\n"]).unwrap();
    assert_eq!(merged.len(), 2);
    // Duplicate across separate sections is rejected globally.
    assert!(parse_split_point_sections(&[b"feature_a_entry\talpha\n", b"feature_a_entry\tbeta\n"]).is_err());

    // End-to-end merge of two `.rune_split_points` custom sections inside one WASM binary.
    let multi_sec = build_fixture_wasm(&FixtureOptions {
        split_point_sections: vec![
            "feature_a_entry\talpha\n".into(),
            "feature_b_entry\tbeta\n".into(),
        ],
        ..Default::default()
    });
    let out = split_wasm_bytes(&multi_sec, false).expect("merge multiple split point sections");
    assert_eq!(out.manifest.chunks.len(), 2);

    let no_split = build_fixture_wasm(&FixtureOptions { split_point_sections: vec![], ..Default::default() });
    assert!(split_wasm_bytes(&no_split, false).unwrap_err().message.contains(SPLIT_POINTS_SECTION));

    let no_relocs = build_fixture_wasm(&FixtureOptions { include_relocs: false, ..Default::default() });
    assert!(split_wasm_bytes(&no_relocs, false).unwrap_err().message.contains("--emit-relocs"));

    let unknown_sym = build_fixture_wasm(&FixtureOptions {
        split_point_sections: vec!["does_not_exist\talpha\n".into()],
        ..Default::default()
    });
    assert!(split_wasm_bytes(&unknown_sym, false).unwrap_err().message.contains("does_not_exist"));

    let imported_sym = build_fixture_wasm(&FixtureOptions {
        split_point_sections: vec!["__wbg_log\talpha\n".into()],
        ..Default::default()
    });
    assert!(split_wasm_bytes(&imported_sym, false).unwrap_err().message.contains("imported/undefined"));
}

#[test]
fn splits_with_padded_relocs_addends_type_index_leb_data_relocs_and_table_reachability() {
    let fixture = build_fixture_wasm(&FixtureOptions::default());
    let output = split_wasm_bytes(&fixture, false).expect("split fixture");

    assert!(is_valid_build_id(&output.manifest.build_id));
    assert!(is_valid_blake3_hex(&output.manifest.main.hash));
    assert_eq!(output.manifest.main.file, "main.wasm");

    let shared_meta = output.manifest.shared.as_ref().expect("shared chunk expected");
    assert!(is_valid_blake3_hex(&shared_meta.hash));
    assert_eq!(shared_meta.file, format!("shared.{}.wasm", &shared_meta.hash[..12]));
    assert!(shared_meta.split_points.is_empty());

    assert_eq!(output.manifest.chunks.len(), 2);
    let alpha_meta = &output.manifest.chunks[0];
    let beta_meta = &output.manifest.chunks[1];
    assert_eq!(alpha_meta.name, "alpha");
    assert_eq!(alpha_meta.split_points, vec!["feature_a_entry"]);
    assert_eq!(alpha_meta.file, format!("alpha.{}.wasm", &alpha_meta.hash[..12]));
    assert_eq!(beta_meta.name, "beta");
    assert_eq!(beta_meta.split_points, vec!["feature_b_entry"]);
    assert_eq!(beta_meta.file, format!("beta.{}.wasm", &beta_meta.hash[..12]));

    // Validate every emitted binary; `rune_build_id` is in `main.wasm` ONLY (chunks stay content-addressed).
    for (file, bytes) in &output.files {
        Validator::new()
            .validate_all(bytes)
            .unwrap_or_else(|err| panic!("{file} failed validation: {err}"));
    }
    assert_eq!(
        read_build_id(&output.files["main.wasm"]).unwrap().as_deref(),
        Some(output.manifest.build_id.as_str())
    );
    assert_eq!(read_build_id(&output.files[&shared_meta.file]).unwrap(), None);
    assert_eq!(read_build_id(&output.files[&alpha_meta.file]).unwrap(), None);
    assert_eq!(read_build_id(&output.files[&beta_meta.file]).unwrap(), None);

    // Inspect main.wasm: preserves exports/imports, keeps table_cb + table_cb_data, patches reloc.DATA!
    let main = inspect_module(&output.files["main.wasm"]);
    assert_eq!(main.exports.get("main_entry"), Some(&ExternalKind::Func));
    assert_eq!(main.exports.get("memory"), Some(&ExternalKind::Memory));
    assert_eq!(main.exports.get("__indirect_function_table"), Some(&ExternalKind::Table));
    assert_eq!(main.exports.get("__stack_pointer"), Some(&ExternalKind::Global));
    assert!(!main.exports.contains_key("feature_a_entry"));
    assert!(!main.exports.contains_key("feature_b_entry"));
    assert!(main.has_call_indirect);
    assert!(main.imports.contains(&("wbg".into(), "__wbg_log".into())));
    assert!(main.imports.contains(&("./snippets/app/inline0.js".into(), "js_helper".into())));
    // main_entry + main_helper + table_cb + 2 dispatch trampolines = 5 defined functions.
    assert_eq!(main.defined_func_count, 5);
    // `main` active element segment only has slot 1 (table_cb), NEVER any unloaded chunk slot!
    assert_eq!(main.active_elem_slots, vec![1]);
    // Both `main_data` (with patched reloc.DATA!) and `table_cb_data` (reachable via table!) stay in main.
    assert_eq!(main.data_payloads.len(), 2);
    let main_seg = &main.data_payloads[0];
    assert_eq!(&main_seg[0..4], &1u32.to_le_bytes(), "reloc.DATA TableIndexI32 patched to slot 1");
    assert_eq!(&main_seg[4..8], &1032u32.to_le_bytes(), "reloc.DATA MemoryAddrI32 patched with +8 addend");
    assert_eq!(&main_seg[8..], b"MAIN_DATA");
    assert_eq!(main.data_payloads[1], b"TABLE_CB_DATA");
    // Padded 5-byte relocations preserved in main; input type 3 genuinely remapped to output type 2.
    assert!(main.calls.iter().any(|&(_, len)| len == 6), "5-byte padded FunctionIndexLeb preserved");
    assert!(
        main.call_indirects.contains(&(2, 7)),
        "TypeIndexLeb in main must remap input type 3 -> output type 2 with 5-byte padded width: {:?}",
        main.call_indirects
    );

    // Inspect shared.<hash12>.wasm: extracted ONCE, zero duplication.
    let shared = inspect_module(&output.files[&shared_meta.file]);
    assert_eq!(shared.defined_func_count, 2);
    let shared_util = encode_ranked_export_name("_s", 0);
    assert_eq!(shared.exports.get(&shared_util), Some(&ExternalKind::Func));
    assert_eq!(shared.data_payloads, vec![b"SHARED_BOTH_".to_vec()]);
    assert!(shared.imports.contains(&(MAIN_IMPORT_MODULE.into(), "memory".into())));

    // Inspect alpha.<hash12>.wasm: non-zero +4 addend patched to 2052 in 5-byte padded SLEB128 + TypeIndexLeb patched!
    let alpha = inspect_module(&output.files[&alpha_meta.file]);
    assert_eq!(alpha.exports.get("feature_a_entry"), Some(&ExternalKind::Func));
    assert_eq!(alpha.defined_func_count, 2);
    assert_eq!(alpha.data_payloads, vec![b"ALPHA_ONLY__".to_vec()]);
    assert_eq!(alpha.active_elem_slots.len(), 1);
    assert!(alpha.imports.contains(&(SHARED_IMPORT_MODULE.into(), shared_util)));
    assert!(
        alpha.i32_consts.contains(&(2052, 6)),
        "MemoryAddrSleb with +4 addend must patch to 2052 preserving 5-byte padded width: {:?}",
        alpha.i32_consts
    );
    assert!(
        alpha.call_indirects.contains(&(2, 7)),
        "TypeIndexLeb in chunk must remap input type 3 -> output type 2 with 5-byte padded width: {:?}",
        alpha.call_indirects
    );
    assert_eq!(alpha_meta.imports, vec!["main", "shared"]);
    assert_eq!(beta_meta.imports, vec!["main", "shared"]);

    let beta = inspect_module(&output.files[&beta_meta.file]);
    assert_eq!(beta.exports.get("feature_b_entry"), Some(&ExternalKind::Func));
    assert_eq!(beta.defined_func_count, 2);
    assert_eq!(beta.data_payloads, vec![b"BETA_ONLY".to_vec()]);
    assert_eq!(beta.active_elem_slots.len(), 1);
    assert_ne!(alpha.active_elem_slots[0], beta.active_elem_slots[0]);
}

#[test]
fn unrelated_edit_to_chunk_b_preserves_delivered_chunk_a_bytes_and_filename() {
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

    // Exact delivered bytes on disk (ZERO stripping!) and content-hashed filename stay byte-identical.
    assert_eq!(alpha1.file, alpha2.file);
    assert_eq!(alpha1.hash, alpha2.hash);
    assert_eq!(out1.files[&alpha1.file], out2.files[&alpha2.file]);
    assert_eq!(chunk_filename("alpha", &out2.files[&alpha2.file]), alpha2.file);
    assert_eq!(chunk_hash_hex("alpha", &out2.files[&alpha2.file]), alpha2.hash);

    // Delivered shared chunk bytes also stay 100% byte-identical without stripping.
    let shared1 = out1.manifest.shared.as_ref().unwrap();
    let shared2 = out2.manifest.shared.as_ref().unwrap();
    assert_eq!(shared1.file, shared2.file);
    assert_eq!(out1.files[&shared1.file], out2.files[&shared2.file]);

    // Chunk B changed, updating beta's filename/hash and main.wasm's build_id.
    assert_ne!(beta1.file, beta2.file);
    assert_ne!(out1.manifest.build_id, out2.manifest.build_id);
    assert_eq!(
        read_build_id(&out2.files["main.wasm"]).unwrap().as_deref(),
        Some(out2.manifest.build_id.as_str())
    );
}

#[test]
fn shared_data_only_records_shared_import_on_feature_chunks() {
    let fixture = build_fixture_wasm(&FixtureOptions {
        include_shared_func: false,
        include_shared_data_direct: true,
        ..Default::default()
    });
    let out = split_wasm_bytes(&fixture, false).expect("split shared data-only");
    let shared_meta = out.manifest.shared.as_ref().expect("shared data-only chunk expected");
    let shared = inspect_module(&out.files[&shared_meta.file]);
    assert_eq!(shared.defined_func_count, 0);
    assert_eq!(shared.data_payloads, vec![b"SHARED_BOTH_".to_vec()]);
    assert!(out.manifest.chunks[0].imports.contains(&"shared".to_string()));
    assert!(out.manifest.chunks[1].imports.contains(&"shared".to_string()));
}

#[test]
fn pre_opt_to_finalize_manifest_round_trip_updates_hashes_files_and_build_id() {
    let tmp = TempDir::new("finalize");
    let input_path = tmp.path().join("app.wasm");
    let out_dir = tmp.path().join("dist");
    fs::write(&input_path, build_fixture_wasm(&FixtureOptions::default())).unwrap();

    let pre = split_wasm_file(&input_path, &out_dir, true, None).expect("pre-opt split");
    assert_eq!(pre.main.brotli_bytes, None);
    assert!(pre.chunks.iter().all(|c| c.brotli_bytes.is_none()));

    let raw_json = fs::read_to_string(out_dir.join("split-manifest.json")).unwrap();
    assert_eq!(SplitManifest::from_json_str(&raw_json).unwrap(), pre);

    // Simulate `wasm-opt` stripping custom sections from main.wasm and modifying beta.wasm.
    let old_main = fs::read(out_dir.join(&pre.main.file)).unwrap();
    fs::write(out_dir.join(&pre.main.file), strip_build_id_section(&old_main).unwrap()).unwrap();

    let alpha_before = fs::read(out_dir.join(&pre.chunks[0].file)).unwrap();
    let old_beta_file = pre.chunks[1].file.clone();
    let mut opt_beta = fs::read(out_dir.join(&old_beta_file)).unwrap();
    write_custom_section("opt_sim", b"optimized", &mut opt_beta);
    Validator::new().validate_all(&opt_beta).unwrap();
    let expected_beta_file = chunk_filename("beta", &opt_beta);
    fs::write(out_dir.join(&old_beta_file), &opt_beta).unwrap();

    let fin = finalize_manifest_dir(&out_dir, None).expect("finalize manifest");
    assert_ne!(fin.build_id, pre.build_id);
    assert_eq!(fin.chunks[0].file, pre.chunks[0].file);
    assert_eq!(fin.chunks[0].split_points, vec!["feature_a_entry"]);
    assert_eq!(fs::read(out_dir.join(&fin.chunks[0].file)).unwrap(), alpha_before);
    assert_eq!(fin.chunks[1].file, expected_beta_file);
    assert_eq!(fs::read(out_dir.join(&expected_beta_file)).unwrap(), opt_beta);
    assert!(!out_dir.join(&old_beta_file).exists(), "stale pre-opt chunk should be removed");

    let mut expected_files: BTreeSet<String> = BTreeSet::new();
    expected_files.insert(fin.main.file.clone());
    if let Some(s) = &fin.shared { expected_files.insert(s.file.clone()); }
    for c in &fin.chunks { expected_files.insert(c.file.clone()); }
    for file in &expected_files {
        Validator::new().validate_all(&fs::read(out_dir.join(file)).unwrap()).unwrap();
    }
    assert_eq!(
        read_build_id(&fs::read(out_dir.join(&fin.main.file)).unwrap()).unwrap().as_deref(),
        Some(fin.build_id.as_str())
    );
    assert_eq!(fin.main.raw_bytes, fs::metadata(out_dir.join(&fin.main.file)).unwrap().len());

    // Re-running finalize_manifest_dir is idempotent.
    assert_eq!(finalize_manifest_dir(&out_dir, None).expect("idempotent finalize"), fin);
}

#[test]
fn omits_shared_chunk_when_chunks_share_no_helpers_or_data() {
    let fixture = build_fixture_wasm(&FixtureOptions {
        include_shared_func: false,
        include_shared_data_direct: false,
        ..Default::default()
    });
    let output = split_wasm_bytes(&fixture, false).expect("split without shared");
    assert_eq!(output.manifest.shared, None);
    let json = output.manifest.to_json_string().unwrap();
    assert!(json.contains("\"shared\": null"));
    assert!(!output.manifest.chunks[0].imports.contains(&"shared".to_string()));
    assert!(!output.manifest.chunks[1].imports.contains(&"shared".to_string()));
}

#[test]
fn preserves_wasm_bindgen_metadata_on_main_and_routes_chunk_host_imports_through_main() {
    let fixture = build_fixture_wasm(&FixtureOptions {
        beta_calls_host_import: true,
        include_shared_func: false,
        ..Default::default()
    });
    let output = split_wasm_bytes(&fixture, false).expect("split with chunk host import");

    let main = inspect_module(&output.files["main.wasm"]);
    assert_eq!(
        main.custom_sections.get("__wasm_bindgen_unstable").map(Vec::as_slice),
        Some(b"WBG_UNSTABLE_METADATA_V1".as_slice()),
        "__wasm_bindgen_unstable must survive verbatim on main.wasm"
    );
    let host_log = encode_ranked_export_name("_h", 0);
    assert_eq!(main.exports.get(&host_log), Some(&ExternalKind::Func));
    assert!(!main.exports.keys().any(|k| k.starts_with("__rune_host_")));

    let beta_meta = &output.manifest.chunks[1];
    assert_eq!(beta_meta.imports, vec!["main"]);
    let beta = inspect_module(&output.files[&beta_meta.file]);
    assert!(
        !beta.custom_sections.contains_key("__wasm_bindgen_unstable"),
        "__wasm_bindgen_unstable must be omitted from split chunks"
    );
    assert!(beta.imports.contains(&(MAIN_IMPORT_MODULE.into(), host_log)));
    assert!(
        beta.imports
            .iter()
            .all(|(m, _)| m == MAIN_IMPORT_MODULE || m == SHARED_IMPORT_MODULE),
        "split chunks must only import from {MAIN_IMPORT_MODULE}/{SHARED_IMPORT_MODULE}, got {:?}",
        beta.imports
    );
}