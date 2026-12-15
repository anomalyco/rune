//! Vulkan 1.1+ Standalone SPIR-V layout sanitizer & verifier (`VUID-StandaloneSpirv-None-10684`).
//!
//! Per Vulkan 1.1+ Standalone SPIR-V rules, explicit layout decorations (`ArrayStride`,
//! `MatrixStride`, `Offset`, `Block`) must NOT appear on types referenced by `Workgroup`,
//! `Private`, `Function`, `Input`, `Output`, `UniformConstant`, or `CrossWorkgroup` storage
//! classes unless `WorkgroupMemoryExplicitLayoutKHR` is enabled.
//!
//! Naga's `spv-out` backend unconditionally emits `OpDecorate %id ArrayStride <stride>` on every
//! `OpTypeArray`, including workgroup-only arrays such as `field.wgsl`'s
//! `var<workgroup> local_ids: array<u32, 256>`. This pass removes illegal `ArrayStride`
//! decorations on arrays not used by explicit-layout interface storage classes (and clones shared
//! `OpTypeArray` definitions when an array type is used in both explicit and non-explicit storage
//! classes), then verifies zero violations remain.

use std::collections::{BTreeMap, BTreeSet};

const OP_TYPE_ARRAY: u16 = 28;
const OP_TYPE_RUNTIME_ARRAY: u16 = 29;
const OP_TYPE_STRUCT: u16 = 30;
const OP_TYPE_POINTER: u16 = 32;
const OP_DECORATE: u16 = 71;

const DEC_BLOCK: u32 = 2;
const DEC_BUFFER_BLOCK: u32 = 3;
const DEC_ARRAY_STRIDE: u32 = 6;

const SC_UNIFORM: u32 = 2;
const SC_PUSH_CONSTANT: u32 = 9;
const SC_STORAGE_BUFFER: u32 = 12;
const SC_PHYSICAL_STORAGE_BUFFER: u32 = 5349;

const SC_UNIFORM_CONSTANT: u32 = 0;
const SC_INPUT: u32 = 1;
const SC_OUTPUT: u32 = 3;
const SC_WORKGROUP: u32 = 4;
const SC_CROSS_WORKGROUP: u32 = 5;
const SC_PRIVATE: u32 = 6;
const SC_FUNCTION: u32 = 7;

fn is_explicit_storage_class(sc: u32) -> bool {
    matches!(
        sc,
        SC_UNIFORM | SC_PUSH_CONSTANT | SC_STORAGE_BUFFER | SC_PHYSICAL_STORAGE_BUFFER
    )
}

fn is_non_explicit_storage_class(sc: u32) -> bool {
    matches!(
        sc,
        SC_UNIFORM_CONSTANT
            | SC_INPUT
            | SC_OUTPUT
            | SC_WORKGROUP
            | SC_CROSS_WORKGROUP
            | SC_PRIVATE
            | SC_FUNCTION
    )
}

struct TypeGraph {
    arrays: BTreeMap<u32, (u32, u32)>,
    runtime_arrays: BTreeMap<u32, u32>,
    structs: BTreeMap<u32, Vec<u32>>,
    pointers: BTreeMap<u32, (u32, u32)>,
    block_structs: BTreeSet<u32>,
    array_stride_ids: BTreeSet<u32>,
}

fn scan_graph(words: &[u32]) -> Result<TypeGraph, String> {
    if words.len() < 5 {
        return Err("SPIR-V stream shorter than 5-word header".to_owned());
    }
    let mut g = TypeGraph {
        arrays: BTreeMap::new(),
        runtime_arrays: BTreeMap::new(),
        structs: BTreeMap::new(),
        pointers: BTreeMap::new(),
        block_structs: BTreeSet::new(),
        array_stride_ids: BTreeSet::new(),
    };

    let mut pos = 5usize;
    while pos < words.len() {
        let head = words[pos];
        let wc = (head >> 16) as usize;
        let op = (head & 0xFFFF) as u16;
        if wc == 0 || pos + wc > words.len() {
            return Err(format!("malformed SPIR-V instruction at word {pos} (wc={wc})"));
        }
        let inst = &words[pos..pos + wc];
        match op {
            OP_TYPE_ARRAY if wc >= 4 => {
                g.arrays.insert(inst[1], (inst[2], inst[3]));
            }
            OP_TYPE_RUNTIME_ARRAY if wc >= 3 => {
                g.runtime_arrays.insert(inst[1], inst[2]);
            }
            OP_TYPE_STRUCT if wc >= 2 => {
                g.structs.insert(inst[1], inst[2..].to_vec());
            }
            OP_TYPE_POINTER if wc >= 4 => {
                g.pointers.insert(inst[1], (inst[2], inst[3]));
            }
            OP_DECORATE if wc >= 3 => {
                let target = inst[1];
                let dec = inst[2];
                if dec == DEC_BLOCK || dec == DEC_BUFFER_BLOCK {
                    g.block_structs.insert(target);
                } else if dec == DEC_ARRAY_STRIDE {
                    g.array_stride_ids.insert(target);
                }
            }
            _ => {}
        }
        pos += wc;
    }
    Ok(g)
}

fn mark_reachable(g: &TypeGraph, root: u32, visited: &mut BTreeSet<u32>) {
    if !visited.insert(root) {
        return;
    }
    if let Some(&(elem, _)) = g.arrays.get(&root) {
        mark_reachable(g, elem, visited);
    } else if let Some(&elem) = g.runtime_arrays.get(&root) {
        mark_reachable(g, elem, visited);
    } else if let Some(members) = g.structs.get(&root) {
        for &m in members {
            mark_reachable(g, m, visited);
        }
    }
}

/// Strips illegal `OpDecorate %id ArrayStride` on arrays not used by explicit-layout storage
/// classes, and clones any `OpTypeArray` shared between explicit and non-explicit storage classes
/// so non-explicit pointers reference an undecorated `OpTypeArray`.
pub fn sanitize_vulkan_array_strides(words: &mut Vec<u32>) -> Result<(), String> {
    let g = scan_graph(words)?;
    let mut explicit_types = BTreeSet::new();
    for &s in &g.block_structs {
        mark_reachable(&g, s, &mut explicit_types);
    }
    for &(sc, pointee) in g.pointers.values() {
        if is_explicit_storage_class(sc) {
            mark_reachable(&g, pointee, &mut explicit_types);
        }
    }

    let mut non_explicit_types = BTreeSet::new();
    for &(sc, pointee) in g.pointers.values() {
        if is_non_explicit_storage_class(sc) {
            mark_reachable(&g, pointee, &mut non_explicit_types);
        }
    }

    let drop_stride: BTreeSet<u32> = g
        .array_stride_ids
        .iter()
        .copied()
        .filter(|id| g.arrays.contains_key(id) && !explicit_types.contains(id))
        .collect();

    let mut bound = words[3];
    let mut cloned_arrays: BTreeMap<u32, u32> = BTreeMap::new();
    for &id in &g.array_stride_ids {
        if g.arrays.contains_key(&id)
            && explicit_types.contains(&id)
            && non_explicit_types.contains(&id)
        {
            cloned_arrays.insert(id, bound);
            bound += 1;
        }
    }

    if drop_stride.is_empty() && cloned_arrays.is_empty() {
        return Ok(());
    }

    let mut out = Vec::with_capacity(words.len() + cloned_arrays.len() * 4);
    out.extend_from_slice(&words[..5]);
    out[3] = bound;

    let mut pos = 5usize;
    while pos < words.len() {
        let head = words[pos];
        let wc = (head >> 16) as usize;
        let op = (head & 0xFFFF) as u16;
        let inst = &words[pos..pos + wc];

        if op == OP_DECORATE && wc >= 3 && inst[2] == DEC_ARRAY_STRIDE && drop_stride.contains(&inst[1]) {
            pos += wc;
            continue;
        }

        if op == OP_TYPE_POINTER && wc == 4 && is_non_explicit_storage_class(inst[2]) {
            if let Some(&cloned_id) = cloned_arrays.get(&inst[3]) {
                out.push(inst[0]);
                out.push(inst[1]);
                out.push(inst[2]);
                out.push(cloned_id);
                pos += wc;
                continue;
            }
        }

        out.extend_from_slice(inst);

        if op == OP_TYPE_ARRAY && wc == 4 {
            if let Some(&cloned_id) = cloned_arrays.get(&inst[1]) {
                out.push((4u32 << 16) | u32::from(OP_TYPE_ARRAY));
                out.push(cloned_id);
                out.push(inst[2]);
                out.push(inst[3]);
            }
        }
        pos += wc;
    }

    *words = out;
    Ok(())
}

/// Verifies `VUID-StandaloneSpirv-None-10684` (no `ArrayStride` reachable from `Workgroup` /
/// `Private` / `Function` / `Input` / `Output` storage classes) and valid SPIR-V framing.
pub fn verify_vulkan_layout_rules(label: &str, words: &[u32]) -> Result<(), String> {
    let g = scan_graph(words)?;
    let mut non_explicit_types = BTreeSet::new();
    for &(sc, pointee) in g.pointers.values() {
        if is_non_explicit_storage_class(sc) {
            mark_reachable(&g, pointee, &mut non_explicit_types);
        }
    }
    let bad: Vec<u32> = g
        .array_stride_ids
        .intersection(&non_explicit_types)
        .copied()
        .collect();
    if !bad.is_empty() {
        return Err(format!(
            "{label}: VUID-StandaloneSpirv-None-10684 violation: ArrayStride on non-explicit type(s) {bad:?}"
        ));
    }
    Ok(())
}