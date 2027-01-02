//! Per-entry-point `@group/@binding` uniqueness validation and static reachability reflection.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::WgslError;
use crate::ast::{Module, is_entry_point_fn};

use super::io::{FnUsageCsr, mark_visited};
use super::{GlobalBindingInfo, ValidatedModule};

/// Validates that no entry point statically references two distinct globals with the same
/// `(@group, @binding)` coordinates, per WGSL's entry-point resource interface rules, and returns
/// the sorted indices (into `globals`) of `@group/@binding` resources statically reachable from
/// each entry point in `ast.functions` declaration order.
///
/// Returns an empty `Vec` when the module declares no `@group/@binding` globals.
pub(super) fn validate_entry_point_bindings(
    ast: &Module,
    globals: &[GlobalBindingInfo],
    fn_usage: &FnUsageCsr<'_>,
) -> Result<Vec<Box<[u32]>>, WgslError> {
    if !globals.iter().any(|g| g.group.is_some() && g.binding.is_some()) {
        return Ok(Vec::new());
    }
    let mut visited = vec![0u64; fn_usage.fn_count().div_ceil(64)];
    let mut stack: Vec<u32> = Vec::new();
    let mut reachable_globals = vec![false; globals.len()];
    let mut seen_bindings: HashMap<(u32, u32), usize> = HashMap::new();
    let mut per_entry: Vec<Box<[u32]>> = Vec::new();
    let mut used: Vec<u32> = Vec::new();

    for ep in &ast.functions {
        if !is_entry_point_fn(ep) {
            continue;
        }
        let Some(start) = fn_usage.index_of(ep.name.as_str()) else {
            per_entry.push(Box::default());
            continue;
        };
        visited.fill(0);
        stack.clear();
        reachable_globals.fill(false);
        seen_bindings.clear();
        used.clear();

        if mark_visited(&mut visited, start) {
            stack.push(start);
        }
        while let Some(fn_idx) = stack.pop() {
            for &g_idx in fn_usage.globals(fn_idx) {
                reachable_globals[g_idx] = true;
            }
            for &callee in fn_usage.callees(fn_idx) {
                if mark_visited(&mut visited, callee) {
                    stack.push(callee);
                }
            }
        }

        for (g_idx, g) in globals.iter().enumerate() {
            if !reachable_globals[g_idx] {
                continue;
            }
            if let (Some(gr), Some(bi)) = (g.group, g.binding) {
                if let Some(prev_idx) = seen_bindings.insert((gr, bi), g_idx) {
                    return Err(WgslError::at(
                        ast.globals[g_idx].span,
                        format!(
                            "duplicate @group({gr}) @binding({bi}) on '{}' (also used by '{}' in entry point '{}')",
                            g.name, globals[prev_idx].name, ep.name
                        ),
                    ));
                }
                if let Ok(idx) = u32::try_from(g_idx) {
                    used.push(idx);
                }
            }
        }
        per_entry.push(used.as_slice().into());
    }
    Ok(per_entry)
}

impl ValidatedModule {
    /// Returns the `@group/@binding` globals statically used by `entry_point` (including through
    /// transitive helper calls), in module declaration order, or `None` if `entry_point` does not
    /// exist in this module.
    pub fn entry_point_bindings(&self, entry_point: &str) -> Option<Vec<&GlobalBindingInfo>> {
        let ep_idx = self.entry_points.iter().position(|e| e.name == entry_point)?;
        let Some(indices) = self.entry_point_globals.get(ep_idx) else {
            return Some(Vec::new());
        };
        Some(indices.iter().filter_map(|&i| self.globals.get(i as usize)).collect())
    }
}
