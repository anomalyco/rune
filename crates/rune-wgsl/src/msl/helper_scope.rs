//! Single-pass direct-use and fixed-point helper global reachability for MSL parameter pruning.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::bindings::{FnScope, ReachabilityWalker, ResolvedGlobals};
use super::helpers::entry_stage;
use crate::check::ValidatedModule;

/// Computes a per-helper [`FnScope`] containing only globals transitively referenced by each
/// helper (or its callees), using one direct AST walk per helper plus fixed-point propagation so
/// cyclic helper ASTs still terminate.
pub(super) fn collect_helper_scopes(
    module: &ValidatedModule,
    resolved: &ResolvedGlobals,
    helper_names: &HashSet<String>,
) -> HashMap<String, FnScope> {
    if helper_names.is_empty()
        || (resolved.globals.is_empty()
            && resolved.workgroup_globals.is_empty()
            && resolved.private_globals.is_empty()
            && resolved.sizes_buffer.is_none())
    {
        return HashMap::new();
    }
    let known_globals: HashSet<&str> = module.globals().iter().map(|g| g.name.as_str()).collect();
    let mut walker = ReachabilityWalker {
        fns: HashMap::new(),
        known_globals,
        visited_fns: HashSet::new(),
        reachable_globals: HashSet::new(),
        direct_callees: Vec::new(),
        follow_calls: false,
    };
    let mut names: Vec<&str> = Vec::with_capacity(helper_names.len());
    let mut used: Vec<HashSet<&str>> = Vec::with_capacity(helper_names.len());
    let mut raw_callees: Vec<Vec<&str>> = Vec::with_capacity(helper_names.len());
    for f in &module.ast.functions {
        if entry_stage(&f.attrs).is_some() || !helper_names.contains(&f.name) {
            continue;
        }
        walker.visited_fns.clear();
        walker.reachable_globals.clear();
        walker.direct_callees.clear();
        walker.visit_fn(f);
        names.push(f.name.as_str());
        used.push(std::mem::take(&mut walker.reachable_globals));
        raw_callees.push(std::mem::take(&mut walker.direct_callees));
    }
    let idx_by_name: HashMap<&str, usize> =
        names.iter().enumerate().map(|(i, &n)| (n, i)).collect();
    let edges: Vec<Vec<usize>> = raw_callees
        .into_iter()
        .map(|cs| {
            let mut ids: Vec<usize> =
                cs.into_iter().filter_map(|c| idx_by_name.get(c).copied()).collect();
            ids.sort_unstable();
            ids.dedup();
            ids
        })
        .collect();
    loop {
        let mut changed = false;
        for (i, callees) in edges.iter().enumerate() {
            for &j in callees {
                if i == j {
                    continue;
                }
                let (dst, src) = if i < j {
                    let (a, b) = used.split_at_mut(j);
                    (&mut a[i], &b[0])
                } else {
                    let (a, b) = used.split_at_mut(i);
                    (&mut b[0], &a[j])
                };
                for &g in src {
                    if dst.insert(g) {
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    names
        .into_iter()
        .zip(used)
        .map(|(name, reach_g)| {
            let globals = resolved
                .globals
                .iter()
                .filter(|g| reach_g.contains(g.name.as_str()))
                .cloned()
                .collect();
            let workgroup_globals = resolved
                .workgroup_globals
                .iter()
                .filter(|(n, _)| reach_g.contains(n.as_str()))
                .cloned()
                .collect();
            let private_globals = resolved
                .private_globals
                .iter()
                .filter(|pg| reach_g.contains(pg.name.as_str()))
                .cloned()
                .collect();
            let sizes_buffer =
                resolved.sizes_buffer.filter(|_| resolved.array_len_fns.contains(name));
            (name.to_owned(), FnScope { globals, workgroup_globals, private_globals, sizes_buffer })
        })
        .collect()
}
