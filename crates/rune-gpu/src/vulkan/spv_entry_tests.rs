//! Unit tests for the Android Adreno short SPIR-V `OpEntryPoint` rewriter.

use super::spv_entry::{
    QUALCOMM_VENDOR_ID, needs_short_entry_point_workaround_for, resolve_entry_cstr,
    rewrite_short_entry_points,
};
use crate::builtin_spv::SPIRV_MAGIC;

const OP_ENTRY_POINT: u16 = 15;
const OP_EXECUTION_MODE: u16 = 16;
const OP_NAME: u16 = 5;
const OP_NOP: u16 = 0;

fn push_spv_str(out: &mut Vec<u32>, s: &str) {
    let bytes = s.as_bytes();
    let total = bytes.len() + 1;
    for chunk_start in (0..total).step_by(4) {
        let mut buf = [0u8; 4];
        for (k, slot) in buf.iter_mut().enumerate() {
            let idx = chunk_start + k;
            if idx < bytes.len() {
                *slot = bytes[idx];
            }
        }
        out.push(u32::from_le_bytes(buf));
    }
}

fn entry_point(exec_model: u32, id: u32, name: &str, iface: &[u32]) -> Vec<u32> {
    let mut name_words = Vec::new();
    push_spv_str(&mut name_words, name);
    let wc = 3 + name_words.len() + iface.len();
    let mut inst = Vec::with_capacity(wc);
    inst.push(((wc as u32) << 16) | u32::from(OP_ENTRY_POINT));
    inst.push(exec_model);
    inst.push(id);
    inst.extend_from_slice(&name_words);
    inst.extend_from_slice(iface);
    inst
}

fn make_module(body: &[Vec<u32>]) -> Vec<u32> {
    let mut words = vec![SPIRV_MAGIC, 0x0001_0300, 0, 16, 0];
    for inst in body {
        words.extend_from_slice(inst);
    }
    words
}

fn parse_entries(words: &[u32]) -> Vec<(u32, u32, String, Vec<u32>)> {
    let mut out = Vec::new();
    let mut i = 5;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = (words[i] & 0xFFFF) as u16;
        assert!(wc > 0 && i + wc <= words.len(), "malformed instruction at {i}");
        if op == OP_ENTRY_POINT {
            let mut bytes = Vec::new();
            let mut name_words = 0;
            for (k, &w) in words[i + 3..i + wc].iter().enumerate() {
                let le = w.to_le_bytes();
                if let Some(pos) = le.iter().position(|&b| b == 0) {
                    assert!(le[pos + 1..].iter().all(|&b| b == 0), "non-zero NUL padding");
                    bytes.extend_from_slice(&le[..pos]);
                    name_words = k + 1;
                    break;
                }
                bytes.extend_from_slice(&le);
            }
            assert!(name_words > 0, "missing NUL");
            let name = String::from_utf8(bytes).expect("utf8");
            out.push((words[i + 1], words[i + 2], name, words[i + 3 + name_words..i + wc].to_vec()));
        }
        i += wc;
    }
    assert_eq!(i, words.len());
    out
}

#[test]
fn vendor_gate_targets_android_qualcomm_only() {
    assert!(needs_short_entry_point_workaround_for(QUALCOMM_VENDOR_ID, true));
    assert!(!needs_short_entry_point_workaround_for(QUALCOMM_VENDOR_ID, false));
    assert!(!needs_short_entry_point_workaround_for(0x10DE, true));
    assert!(!needs_short_entry_point_workaround_for(0x8086, false));
}

#[test]
fn skips_single_entry_or_single_short_entry_modules() {
    let single = make_module(&[entry_point(0, 1, "vs", &[3, 4])]);
    assert!(rewrite_short_entry_points(&single).is_none());

    let one_short = make_module(&[
        entry_point(0, 1, "vs", &[3]),
        entry_point(4, 2, "fs_long", &[4]),
    ]);
    assert!(rewrite_short_entry_points(&one_short).is_none());

    let both_long = make_module(&[
        entry_point(0, 1, "vvvv", &[]),
        entry_point(4, 2, "ffff", &[]),
    ]);
    assert!(rewrite_short_entry_points(&both_long).is_none());
}

#[test]
fn rewrites_two_short_entries_preserving_interfaces_and_trailing_instructions() {
    let exec_mode = vec![(3u32 << 16) | u32::from(OP_EXECUTION_MODE), 2, 7];
    let mut op_name = vec![0, 1];
    push_spv_str(&mut op_name, "vs");
    op_name[0] = ((op_name.len() as u32) << 16) | u32::from(OP_NAME);
    let nop = vec![(1u32 << 16) | u32::from(OP_NOP)];

    let words = make_module(&[
        nop.clone(),
        entry_point(0, 1, "vs", &[10, 11]),
        entry_point(4, 2, "fs", &[12]),
        exec_mode.clone(),
        op_name.clone(),
    ]);
    let (rewritten, renames) = rewrite_short_entry_points(&words).expect("rewritten");
    assert_eq!(&rewritten[..5], &words[..5]);
    assert_eq!(&rewritten[5..6], nop.as_slice());

    let entries = parse_entries(&rewritten);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].0, 0);
    assert_eq!(entries[0].1, 1);
    assert!(entries[0].2.len() >= 4 && entries[0].2 != "vs");
    assert_eq!(entries[0].3, vec![10, 11]);
    assert_eq!(entries[1].0, 4);
    assert_eq!(entries[1].1, 2);
    assert!(entries[1].2.len() >= 4 && entries[1].2 != "fs");
    assert_eq!(entries[1].3, vec![12]);
    assert_ne!(entries[0].2, entries[1].2);

    assert_eq!(resolve_entry_cstr(&renames, "vs").unwrap().to_str().unwrap(), entries[0].2);
    assert_eq!(resolve_entry_cstr(&renames, "fs").unwrap().to_str().unwrap(), entries[1].2);
    assert_eq!(resolve_entry_cstr(&renames, "other").unwrap().to_str().unwrap(), "other");
    assert!(resolve_entry_cstr(&renames, "bad\0name").is_err());

    let tail_len = exec_mode.len() + op_name.len();
    assert_eq!(&rewritten[rewritten.len() - tail_len..rewritten.len() - op_name.len()], exec_mode.as_slice());
    assert_eq!(&rewritten[rewritten.len() - op_name.len()..], op_name.as_slice());
}

#[test]
fn rewrites_boundary_lengths_multibyte_utf8_collisions_and_shared_name() {
    let words = make_module(&[entry_point(0, 1, "vvv", &[]), entry_point(4, 2, "f", &[])]);
    let (rewritten, _) = rewrite_short_entry_points(&words).expect("rewritten");
    let entries = parse_entries(&rewritten);
    assert!(entries.iter().all(|e| e.2.len() >= 4));

    let utf8 = make_module(&[entry_point(0, 1, "\u{00E9}a", &[5]), entry_point(4, 2, "b", &[6])]);
    assert_eq!("\u{00E9}a".len(), 3);
    let (rw_utf8, rn_utf8) = rewrite_short_entry_points(&utf8).expect("rewritten utf8");
    let eu = parse_entries(&rw_utf8);
    assert!(eu[0].2.len() >= 4 && eu[1].2.len() >= 4);
    assert_eq!(resolve_entry_cstr(&rn_utf8, "\u{00E9}a").unwrap().to_str().unwrap(), eu[0].2);

    let collide = make_module(&[
        entry_point(0, 1, "vs", &[]),
        entry_point(4, 2, "fs", &[]),
        entry_point(5, 3, "vs_rune", &[]),
        entry_point(5, 4, "vs_ep0", &[]),
    ]);
    let (rw_col, rn_col) = rewrite_short_entry_points(&collide).expect("rewritten collide");
    let ec = parse_entries(&rw_col);
    assert_eq!(ec[2].2, "vs_rune");
    assert_eq!(ec[3].2, "vs_ep0");
    assert_ne!(ec[0].2, "vs_rune");
    assert_ne!(ec[0].2, "vs_ep0");
    assert!(ec[0].2.len() >= 4 && ec[1].2.len() >= 4);
    assert_eq!(resolve_entry_cstr(&rn_col, "vs").unwrap().to_str().unwrap(), ec[0].2);

    let shared = make_module(&[entry_point(0, 1, "m", &[7]), entry_point(4, 2, "m", &[8])]);
    let (rw_sh, rn_sh) = rewrite_short_entry_points(&shared).expect("rewritten shared");
    let es = parse_entries(&rw_sh);
    assert_eq!(es[0].2, es[1].2);
    assert!(es[0].2.len() >= 4);
    assert_eq!(rn_sh.len(), 1);
    assert_eq!(resolve_entry_cstr(&rn_sh, "m").unwrap().to_str().unwrap(), es[0].2);
}

#[test]
fn rejects_malformed_spirv_and_word_count_overflow_safely() {
    assert!(rewrite_short_entry_points(&[]).is_none());
    assert!(rewrite_short_entry_points(&[SPIRV_MAGIC, 0x0001_0300, 0, 1]).is_none());
    assert!(rewrite_short_entry_points(&[0xDEAD_BEEF, 0x0001_0300, 0, 1, 0]).is_none());
    assert!(rewrite_short_entry_points(&[SPIRV_MAGIC, 0x0101_0300, 0, 1, 0]).is_none());
    assert!(rewrite_short_entry_points(&[SPIRV_MAGIC, 0x0001_0300, 0, 0, 0]).is_none());
    assert!(rewrite_short_entry_points(&[SPIRV_MAGIC, 0x0001_0300, 0, 1, 1]).is_none());

    // Prefix each malformed instruction with two valid short entries (`vs`, `fs`) so rejection is
    // exercised independently of the `short_count < 2` early return.
    let vs = entry_point(0, 1, "vs", &[]);
    let fs = entry_point(4, 2, "fs", &[]);
    assert!(rewrite_short_entry_points(&make_module(&[vs.clone(), fs.clone()])).is_some());

    // wc == 0
    assert!(rewrite_short_entry_points(&make_module(&[vs.clone(), fs.clone(), vec![0]])).is_none());
    // wc past end (truncated instruction)
    assert!(rewrite_short_entry_points(&make_module(&[vs.clone(), fs.clone(), vec![5 << 16]])).is_none());
    // OpEntryPoint wc < 4
    let short_ep = vec![(3u32 << 16) | u32::from(OP_ENTRY_POINT), 5, 3];
    assert!(rewrite_short_entry_points(&make_module(&[vs.clone(), fs.clone(), short_ep])).is_none());
    // Missing NUL terminator
    let no_nul = vec![(4u32 << 16) | u32::from(OP_ENTRY_POINT), 5, 3, u32::from_le_bytes(*b"abcd")];
    assert!(rewrite_short_entry_points(&make_module(&[vs.clone(), fs.clone(), no_nul])).is_none());
    // Non-zero byte after NUL in padding
    let bad_pad = vec![(4u32 << 16) | u32::from(OP_ENTRY_POINT), 5, 3, u32::from_le_bytes([b'a', b'b', 0, 1])];
    assert!(rewrite_short_entry_points(&make_module(&[vs.clone(), fs.clone(), bad_pad])).is_none());
    // Invalid UTF-8
    let bad_utf8 = vec![(4u32 << 16) | u32::from(OP_ENTRY_POINT), 5, 3, u32::from_le_bytes([0xFF, 0, 0, 0])];
    assert!(rewrite_short_entry_points(&make_module(&[vs.clone(), fs.clone(), bad_utf8])).is_none());
    // u16::MAX word-count overflow when growing name from 1 word to 2 words
    let max_iface = vec![99u32; u16::MAX as usize - 4];
    let huge = make_module(&[entry_point(0, 1, "vs", &max_iface), fs]);
    assert!(rewrite_short_entry_points(&huge).is_none());
}

#[test]
fn separate_entry_points_gate_targets_android_qualcomm_only() {
    use super::spv_entry::needs_separate_entry_points_for;
    assert!(needs_separate_entry_points_for(QUALCOMM_VENDOR_ID, true));
    assert!(!needs_separate_entry_points_for(QUALCOMM_VENDOR_ID, false));
    assert!(!needs_separate_entry_points_for(0x10DE, true));
    assert!(!needs_separate_entry_points_for(0x13B5, true));
}

#[test]
fn extract_single_entry_point_strips_other_stage_and_colliding_locations() {
    use super::spv_entry::{
        EXEC_MODEL_FRAGMENT, EXEC_MODEL_VERTEX, extract_single_entry_point,
        has_multiple_entry_points,
    };
    const OP_TYPE_VOID: u16 = 19;
    const OP_TYPE_FUNC: u16 = 33;
    const OP_TYPE_FLOAT: u16 = 22;
    const OP_TYPE_PTR: u16 = 32;
    const OP_FUNCTION: u16 = 54;
    const OP_FUNCTION_END: u16 = 56;
    const OP_FUNCTION_CALL: u16 = 57;
    const OP_VARIABLE: u16 = 59;
    const OP_DECORATE: u16 = 71;
    const OP_LABEL: u16 = 248;
    const OP_RETURN: u16 = 253;
    const DEC_LOCATION: u32 = 30;
    const SC_INPUT: u32 = 1;
    const SC_OUTPUT: u32 = 3;
    const SC_UNIFORM: u32 = 2;

    let inst = |op: u16, args: &[u32]| -> Vec<u32> {
        let mut v = Vec::with_capacity(1 + args.len());
        v.push((((1 + args.len()) as u32) << 16) | u32::from(op));
        v.extend_from_slice(args);
        v
    };
    let name_inst = |id: u32, s: &str| -> Vec<u32> {
        let mut nw = Vec::new();
        push_spv_str(&mut nw, s);
        let mut v = Vec::with_capacity(2 + nw.len());
        v.push((((2 + nw.len()) as u32) << 16) | u32::from(OP_NAME));
        v.push(id);
        v.extend_from_slice(&nw);
        v
    };

    // IDs: 1=void, 2=fn()->void, 3=f32, 4=ptr(In,f32), 5=ptr(Out,f32), 6=ptr(Uniform,f32)
    //      10=vs_in(loc 0), 11=vs_out(loc 0), 12=fs_in(loc 0), 13=fs_out(loc 0)
    //      14=vs_ubo, 15=fs_ubo, 20=vs_fn, 21=fs_fn, 22=shared_helper, 23=fs_only_helper
    let mut module = make_module(&[
        entry_point(EXEC_MODEL_VERTEX, 20, "vs", &[10, 11]),
        entry_point(EXEC_MODEL_FRAGMENT, 21, "fs", &[12, 13]),
        inst(OP_EXECUTION_MODE, &[21, 7]), // OriginUpperLeft for fs only
        name_inst(10, "vs_in"),
        name_inst(12, "fs_in"),
        name_inst(20, "vs"),
        name_inst(21, "fs"),
        name_inst(31, "fs_label"),
        inst(OP_DECORATE, &[10, DEC_LOCATION, 0]),
        inst(OP_DECORATE, &[11, DEC_LOCATION, 0]),
        inst(OP_DECORATE, &[12, DEC_LOCATION, 0]),
        inst(OP_DECORATE, &[13, DEC_LOCATION, 0]),
        inst(OP_TYPE_VOID, &[1]),
        inst(OP_TYPE_FUNC, &[2, 1]),
        inst(OP_TYPE_FLOAT, &[3, 32]),
        inst(OP_TYPE_PTR, &[4, SC_INPUT, 3]),
        inst(OP_TYPE_PTR, &[5, SC_OUTPUT, 3]),
        inst(OP_TYPE_PTR, &[6, SC_UNIFORM, 3]),
        inst(OP_VARIABLE, &[4, 10, SC_INPUT]),
        inst(OP_VARIABLE, &[5, 11, SC_OUTPUT]),
        inst(OP_VARIABLE, &[4, 12, SC_INPUT]),
        inst(OP_VARIABLE, &[5, 13, SC_OUTPUT]),
        inst(OP_VARIABLE, &[6, 14, SC_UNIFORM]),
        inst(OP_VARIABLE, &[6, 15, SC_UNIFORM]),
        // shared_helper (22)
        inst(OP_FUNCTION, &[1, 22, 0, 2]),
        inst(OP_LABEL, &[32]),
        inst(OP_RETURN, &[]),
        inst(OP_FUNCTION_END, &[]),
        // fs_only_helper (23) references fs_ubo (15) via OpNop-free operand (OpLoad = 61)
        inst(OP_FUNCTION, &[1, 23, 0, 2]),
        inst(OP_LABEL, &[33]),
        inst(61, &[3, 40, 15]),
        inst(OP_RETURN, &[]),
        inst(OP_FUNCTION_END, &[]),
        // vs (20) calls shared_helper (22) and loads vs_ubo (14)
        inst(OP_FUNCTION, &[1, 20, 0, 2]),
        inst(OP_LABEL, &[30]),
        inst(61, &[3, 41, 14]),
        inst(OP_FUNCTION_CALL, &[1, 42, 22]),
        inst(OP_RETURN, &[]),
        inst(OP_FUNCTION_END, &[]),
        // fs (21) calls shared_helper (22) and fs_only_helper (23)
        inst(OP_FUNCTION, &[1, 21, 0, 2]),
        inst(OP_LABEL, &[31]),
        inst(OP_FUNCTION_CALL, &[1, 43, 22]),
        inst(OP_FUNCTION_CALL, &[1, 44, 23]),
        inst(OP_RETURN, &[]),
        inst(OP_FUNCTION_END, &[]),
    ]);
    module[3] = 64; // bound

    assert!(has_multiple_entry_points(&module));

    let (vs_words, vs_name) =
        extract_single_entry_point(&module, EXEC_MODEL_VERTEX, None).expect("split vs");
    assert_eq!(vs_name, "vs");
    assert!(!has_multiple_entry_points(&vs_words));
    assert!(extract_single_entry_point(&vs_words, EXEC_MODEL_VERTEX, Some("vs")).is_none());
    let vs_entries = parse_entries(&vs_words);
    assert_eq!(vs_entries, vec![(EXEC_MODEL_VERTEX, 20, "vs".to_owned(), vec![10, 11])]);

    let collect = |words: &[u32]| {
        let (mut vars, mut funcs, mut exec_modes, mut decs, mut names) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut i = 5;
        while i < words.len() {
            let wc = (words[i] >> 16) as usize;
            let op = (words[i] & 0xFFFF) as u16;
            match op {
                OP_VARIABLE => vars.push(words[i + 2]),
                OP_FUNCTION => funcs.push(words[i + 2]),
                OP_EXECUTION_MODE => exec_modes.push(words[i + 1]),
                OP_DECORATE => decs.push(words[i + 1]),
                OP_NAME => names.push(words[i + 1]),
                _ => {}
            }
            i += wc;
        }
        (vars, funcs, exec_modes, decs, names)
    };

    let (vars, funcs, exec_modes, decs, names) = collect(&vs_words);
    assert_eq!(vars, vec![10, 11, 14]);
    assert_eq!(funcs, vec![22, 20]);
    assert!(exec_modes.is_empty());
    assert_eq!(decs, vec![10, 11]);
    assert_eq!(names, vec![10, 20]);

    let (fs_words, fs_name) =
        extract_single_entry_point(&module, EXEC_MODEL_FRAGMENT, Some("fs")).expect("split fs");
    assert_eq!(fs_name, "fs");
    let (vars, funcs, exec_modes, decs, names) = collect(&fs_words);
    assert_eq!(vars, vec![12, 13, 15]);
    assert_eq!(funcs, vec![22, 23, 21]);
    assert_eq!(exec_modes, vec![21]);
    assert_eq!(decs, vec![12, 13]);
    assert_eq!(names, vec![12, 21]);
}

#[test]
fn extract_single_entry_point_splits_builtin_flat_archive_without_location_collisions() {
    use rune_core::{HashMap, HashSet};
    use super::spv_entry::{extract_single_entry_point, has_multiple_entry_points};
    use crate::builtin_spv::{lookup_builtin_spv_key, spv_table};

    const OP_VARIABLE: u16 = 59;
    const OP_DECORATE: u16 = 71;
    const DEC_LOCATION: u32 = 30;
    const DEC_INDEX: u32 = 32;

    for entry in spv_table::FLAT_ENTRIES {
        let words = lookup_builtin_spv_key(entry.key).expect("flat SPV entry must resolve");
        assert!(has_multiple_entry_points(words), "expected multi-entry flat SPV {}", entry.key);
        for (exec_model, _fid, name, _iface) in parse_entries(words) {
            let (split, resolved) =
                extract_single_entry_point(words, exec_model, Some(&name))
                    .unwrap_or_else(|| panic!("failed to split {} ({name})", entry.key));
            assert_eq!(resolved, name);
            let parsed = parse_entries(&split);
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].0, exec_model);
            assert_eq!(parsed[0].2, name);

            let mut locs: HashMap<u32, u32> = HashMap::default();
            let mut idxs: HashMap<u32, u32> = HashMap::default();
            let mut seen: HashSet<(u32, u32, u32)> = HashSet::default();
            let mut i = 5;
            while i < split.len() {
                let wc = (split[i] >> 16) as usize;
                let op = (split[i] & 0xFFFF) as u16;
                if op == OP_DECORATE && wc >= 4 {
                    if split[i + 2] == DEC_LOCATION {
                        locs.insert(split[i + 1], split[i + 3]);
                    } else if split[i + 2] == DEC_INDEX {
                        idxs.insert(split[i + 1], split[i + 3]);
                    }
                } else if op == OP_VARIABLE && wc >= 4 {
                    let (id, sc) = (split[i + 2], split[i + 3]);
                    if (sc == 1 || sc == 3)
                        && let Some(&loc) = locs.get(&id)
                    {
                        let idx = idxs.get(&id).copied().unwrap_or(0);
                        assert!(
                            seen.insert((sc, loc, idx)),
                            "duplicate (sc={sc}, loc={loc}, idx={idx}) in {} ({name})",
                            entry.key
                        );
                    }
                }
                i += wc;
            }
        }
    }
}

#[test]
fn builtin_spv_bypass_matches_only_affected_android_mali_g51() {
    use super::spv_entry::{
        MALI_G51_DEVICE_ID, MALI_R18P0_DRIVER_VERSION, needs_builtin_spv_bypass_for,
    };
    let arm = crate::present_policy::ARM_VENDOR_ID;
    assert!(needs_builtin_spv_bypass_for(arm, MALI_G51_DEVICE_ID, MALI_R18P0_DRIVER_VERSION, true));
    assert!(needs_builtin_spv_bypass_for(arm, MALI_G51_DEVICE_ID, MALI_R18P0_DRIVER_VERSION - 1, true));
    // Newer Mali-G51 drivers, other ARM GPUs, other vendors, and non-Android hosts keep builtin_spv.
    assert!(!needs_builtin_spv_bypass_for(arm, MALI_G51_DEVICE_ID, MALI_R18P0_DRIVER_VERSION + 1, true));
    assert!(!needs_builtin_spv_bypass_for(arm, 0x9202_0010, MALI_R18P0_DRIVER_VERSION, true));
    assert!(!needs_builtin_spv_bypass_for(QUALCOMM_VENDOR_ID, MALI_G51_DEVICE_ID, MALI_R18P0_DRIVER_VERSION, true));
    assert!(!needs_builtin_spv_bypass_for(arm, MALI_G51_DEVICE_ID, MALI_R18P0_DRIVER_VERSION, false));
}
