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
