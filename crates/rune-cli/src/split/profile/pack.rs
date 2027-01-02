//! Crate-grouped `cold-N` chunk packing and optional build-only layout sidecar for
//! `rune split --profile`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;

use crate::CliError;
use crate::args::error_fmt;
use crate::split::dense::DenseBitSet;
use crate::split::profile::plan::reloc_data_segment;
use crate::split::reloc::ParsedModule;

/// Header line written at the top of `--layout-out` sidecar files.
pub const LAYOUT_HEADER: &str = "# rune-split-layout-v1";

/// Header line written at the top of `--slots-out` sidecar files.
pub const SLOTS_HEADER: &str = "# rune-split-slots-v1";

/// One placeholder-stub slot mapping written to a `--slots-out` sidecar
/// (`<slot>\t<chunk>\t<symbol>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotMapEntry {
    pub slot: u32,
    pub chunk: String,
    pub symbol: String,
}

/// Parses a build-only `cold-N` layout sidecar (`<chunk>\t<symbol>` per line).
///
/// Kept separate from `split-manifest.json` so runtime page loads never download per-function
/// symbol tables.
pub fn parse_cold_layout(text: &str) -> Result<BTreeMap<String, String>, CliError> {
    let mut map = BTreeMap::new();
    for (line_no, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((chunk, symbol)) = line.split_once('\t') else {
            return Err(error_fmt(format_args!(
                "invalid split layout line {}: expected `<chunk>\\t<symbol>`",
                line_no + 1
            )));
        };
        if !is_valid_cold_chunk_name(chunk) {
            return Err(error_fmt(format_args!(
                "invalid cold chunk name `{chunk}` on split layout line {}",
                line_no + 1
            )));
        }
        if symbol.is_empty() {
            return Err(error_fmt(format_args!(
                "empty symbol name on split layout line {}",
                line_no + 1
            )));
        }
        map.insert(symbol.to_owned(), chunk.to_owned());
    }
    Ok(map)
}

/// Formats `(chunk_name, sorted_symbols)` into a deterministic `--layout-out` sidecar string.
pub fn format_cold_layout(entries: &[(String, Vec<String>)]) -> String {
    let mut out = String::from(LAYOUT_HEADER);
    out.push('\n');
    for (chunk, syms) in entries {
        for sym in syms {
            writeln!(out, "{chunk}\t{sym}").ok();
        }
    }
    out
}

/// Formats sorted placeholder-stub mappings into a deterministic `--slots-out` sidecar string
/// (`<slot>\t<chunk>\t<symbol>` per line).
pub fn format_slot_map(entries: &[SlotMapEntry]) -> String {
    let mut out = String::from(SLOTS_HEADER);
    out.push('\n');
    for entry in entries {
        writeln!(out, "{}\t{}\t{}", entry.slot, entry.chunk, entry.symbol).ok();
    }
    out
}

/// Parses a build-only placeholder-stub slot map sidecar (`<slot>\t<chunk>\t<symbol>` per line)
/// into `slot -> (chunk, symbol)`.
pub fn parse_slot_map(text: &str) -> Result<BTreeMap<u32, (String, String)>, CliError> {
    let mut map = BTreeMap::new();
    for (line_no, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_slot, rest)) = line.split_once('\t') else {
            return Err(error_fmt(format_args!(
                "invalid split slot map line {}: expected `<slot>\\t<chunk>\\t<symbol>`",
                line_no + 1
            )));
        };
        let Some((chunk, symbol)) = rest.split_once('\t') else {
            return Err(error_fmt(format_args!(
                "invalid split slot map line {}: expected `<slot>\\t<chunk>\\t<symbol>`",
                line_no + 1
            )));
        };
        let slot: u32 = raw_slot.parse().map_err(|_| {
            error_fmt(format_args!(
                "invalid table slot `{raw_slot}` on split slot map line {}",
                line_no + 1
            ))
        })?;
        if !is_valid_slot_chunk_name(chunk) {
            return Err(error_fmt(format_args!(
                "invalid chunk name `{chunk}` on split slot map line {}",
                line_no + 1
            )));
        }
        if symbol.is_empty() {
            return Err(error_fmt(format_args!(
                "empty symbol name on split slot map line {}",
                line_no + 1
            )));
        }
        map.insert(slot, (chunk.to_owned(), symbol.to_owned()));
    }
    Ok(map)
}

fn is_valid_slot_chunk_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains("..")
        && !name.contains(['/', '\\'])
        && !name.bytes().any(|b| b <= b' ')
}

fn is_valid_cold_chunk_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("cold-") else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

fn cold_chunk_num(name: &str) -> usize {
    name.strip_prefix("cold-").and_then(|s| s.parse().ok()).unwrap_or(usize::MAX)
}

/// Extracts a deterministic crate (or top-level module) grouping key from a demangled, legacy
/// (`_ZN...`), or Rust v0 (`_R...`) symbol name. Returns `""` for unnamed or ungrouped symbols.
pub(crate) fn symbol_crate_group(name: Option<&str>) -> &str {
    let Some(name) = name.filter(|s| !s.is_empty()) else {
        return "";
    };
    if let Some(rest) = name.strip_prefix("_ZN") {
        return parse_legacy_crate(rest);
    }
    if let Some(rest) = name.strip_prefix("_R") {
        return parse_v0_crate(rest);
    }
    if let Some((head, _)) = name.split_once("::") {
        let trimmed = head.trim_start_matches(['<', '&', '*', ' ']);
        let end = trimmed.find(['<', ' ', '>', ',']).unwrap_or(trimmed.len());
        return &trimmed[..end];
    }
    ""
}

fn read_len_prefixed(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        return None;
    }
    let len: usize = s[..i].parse().ok()?;
    let end = i.checked_add(len)?;
    s.get(i..end)
}

fn parse_legacy_crate(rest: &str) -> &str {
    let Some(seg) = read_len_prefixed(rest) else {
        return "";
    };
    let seg = seg.strip_prefix("_$LT$").or_else(|| seg.strip_prefix("$LT$")).unwrap_or(seg);
    let seg = seg.split_once("..").map_or(seg, |(head, _)| head);
    let seg = seg.split_once('$').map_or(seg, |(head, _)| head);
    seg
}

fn skip_v0_disambiguator(bytes: &[u8], mut pos: usize) -> Option<usize> {
    if bytes.get(pos) == Some(&b's') {
        pos += 1;
        while pos < bytes.len() && bytes[pos] != b'_' {
            pos += 1;
        }
        if pos >= bytes.len() {
            return None;
        }
        pos += 1;
    }
    Some(pos)
}

fn parse_v0_crate(rest: &str) -> &str {
    let bytes = rest.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        match bytes[pos] {
            b'N' => {
                // Nested path: `N <namespace> <path> <ident>`
                pos += 2;
            }
            b'M' | b'X' | b'Y' => {
                let Some(next) = skip_v0_disambiguator(bytes, pos + 1) else {
                    return "";
                };
                pos = next;
            }
            b'I' => {
                pos += 1;
            }
            b'C' => {
                let Some(mut next) = skip_v0_disambiguator(bytes, pos + 1) else {
                    return "";
                };
                if bytes.get(next) == Some(&b'u') {
                    next += 1;
                }
                return rest.get(next..).and_then(read_len_prefixed).unwrap_or("");
            }
            _ => return "",
        }
    }
    ""
}

fn alloc_cold_name(used: &mut BTreeSet<String>, next_num: &mut usize) -> String {
    loop {
        let candidate = format!("cold-{}", *next_num);
        *next_num += 1;
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
}

fn pack_groups(
    groups: &BTreeMap<&str, Vec<(u32, u64)>>,
    max_chunk_bytes: u64,
) -> Vec<Vec<u32>> {
    let mut buckets: Vec<Vec<u32>> = Vec::new();
    let mut cur: Vec<u32> = Vec::new();
    let mut cur_bytes = 0u64;

    for items in groups.values() {
        if items.is_empty() {
            continue;
        }
        let group_bytes = items.iter().fold(0u64, |acc, &(_, b)| acc.saturating_add(b));
        if group_bytes <= max_chunk_bytes {
            if !cur.is_empty() && cur_bytes.saturating_add(group_bytes) > max_chunk_bytes {
                buckets.push(std::mem::take(&mut cur));
                cur_bytes = 0;
            }
            for &(f, _) in items {
                cur.push(f);
            }
            cur_bytes = cur_bytes.saturating_add(group_bytes);
        } else {
            if !cur.is_empty() {
                buckets.push(std::mem::take(&mut cur));
                cur_bytes = 0;
            }
            for &(f, item_bytes) in items {
                if !cur.is_empty() && cur_bytes.saturating_add(item_bytes) > max_chunk_bytes {
                    buckets.push(std::mem::take(&mut cur));
                    cur_bytes = 0;
                }
                cur.push(f);
                cur_bytes = cur_bytes.saturating_add(item_bytes);
            }
            if !cur.is_empty() {
                buckets.push(std::mem::take(&mut cur));
                cur_bytes = 0;
            }
        }
    }
    if !cur.is_empty() {
        buckets.push(cur);
    }
    buckets
}

/// Packs canonically sorted `cold_funcs` (plus their newly claimed data segments) into named,
/// size-bounded `cold-N` chunks grouped by crate prefix so an edit in one crate does not cascade
/// across later crate boundaries.
///
/// When `previous_layout` is supplied, functions whose previous `cold-N` chunk still has room stay
/// pinned to that exact chunk name; new and overflowing functions are packed by crate group into
/// fresh `cold-N` chunks.
pub(super) fn pack_cold_chunks(
    module: &ParsedModule,
    cold_funcs: &[u32],
    main_data: &DenseBitSet,
    max_chunk_bytes: u64,
    explicit_names: &BTreeSet<String>,
    previous_layout: Option<&BTreeMap<String, String>>,
) -> Vec<(String, Vec<u32>)> {
    if cold_funcs.is_empty() {
        return Vec::new();
    }

    let mut grouped_funcs: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
    for &f in cold_funcs {
        let group = symbol_crate_group(module.func_names.get(f));
        grouped_funcs.entry(group).or_default().push(f);
    }

    let mut claimed_data = main_data.clone();
    let mut queue = VecDeque::new();
    let mut sized_groups: BTreeMap<&str, Vec<(u32, u64)>> = BTreeMap::new();
    for (group, funcs) in grouped_funcs {
        let mut sized = Vec::with_capacity(funcs.len());
        for f in funcs {
            let Some(off) = module.defined_func_offset(f) else { continue };
            let body = &module.bodies[off];
            let fn_bytes = (body.body_range.len() as u64).saturating_add(16);

            queue.clear();
            let mut new_data_bytes = 0u64;
            for &d in module.edges.used_data(&body.used_data) {
                if (d as usize) < module.data_segments.len() && claimed_data.insert(d) {
                    queue.push_back(d);
                }
            }
            for reloc in &body.relocs {
                if let Some(d) = reloc_data_segment(module, reloc.entry.ty, reloc.entry.index)
                    && claimed_data.insert(d)
                {
                    queue.push_back(d);
                }
            }
            while let Some(d) = queue.pop_front() {
                let seg = &module.data_segments[d as usize];
                new_data_bytes =
                    new_data_bytes.saturating_add(seg.data.len() as u64).saturating_add(16);
                for reloc in &seg.relocs {
                    if let Some(next) = reloc_data_segment(module, reloc.entry.ty, reloc.entry.index)
                        && claimed_data.insert(next)
                    {
                        queue.push_back(next);
                    }
                }
            }
            sized.push((f, fn_bytes.saturating_add(new_data_bytes)));
        }
        sized_groups.insert(group, sized);
    }

    let mut used_names = explicit_names.clone();
    let mut out: Vec<(String, Vec<u32>)> = Vec::new();
    let mut unplaced: BTreeMap<&str, Vec<(u32, u64)>> = BTreeMap::new();

    if let Some(prev) = previous_layout {
        let mut pinned: BTreeMap<String, (u64, Vec<u32>)> = BTreeMap::new();
        for (&group, items) in &sized_groups {
            for &(f, item_bytes) in items {
                let target = module
                    .func_names
                    .get(f)
                    .and_then(|sym| prev.get(sym))
                    .filter(|name| !explicit_names.contains(name.as_str()));
                if let Some(chunk_name) = target {
                    let entry = pinned.entry(chunk_name.clone()).or_insert((0, Vec::new()));
                    if entry.1.is_empty() || entry.0.saturating_add(item_bytes) <= max_chunk_bytes {
                        entry.0 = entry.0.saturating_add(item_bytes);
                        entry.1.push(f);
                        continue;
                    }
                }
                unplaced.entry(group).or_default().push((f, item_bytes));
            }
        }
        for (name, (_, funcs)) in pinned {
            if !funcs.is_empty() {
                used_names.insert(name.clone());
                out.push((name, funcs));
            }
        }
        out.sort_unstable_by(|a, b| (cold_chunk_num(&a.0), &a.0).cmp(&(cold_chunk_num(&b.0), &b.0)));
    } else {
        unplaced = sized_groups;
    }

    let mut next_num = 0usize;
    for bucket in pack_groups(&unplaced, max_chunk_bytes) {
        let name = alloc_cold_name(&mut used_names, &mut next_num);
        out.push((name, bucket));
    }
    out
}
