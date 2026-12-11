//! Eager, incremental, and lazy compilation of a script bundle.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::{
    Compiled, ModuleSlot, PsbcBytes, Sources, decode_or_compile, is_script_path, missing_module,
};
use crate::ScriptError;

/// Minimum combined uncached JS/TS source bytes (for modules without `.psbc` bytecode) before
/// [`Sources::compile`] automatically fans out across worker threads (avoids OS thread-spawn
/// overhead on tiny scripts).
#[cfg(not(target_arch = "wasm32"))]
const AUTO_PARALLEL_MIN_SOURCE_BYTES: usize = 16 * 1024;

/// Minimum combined uncached `.psbc` bytes before [`Sources::compile`] automatically fans out
/// decoding across worker threads (decoding `.psbc` is ~20-50x faster than parsing and compiling
/// JS/TS, so small and medium `.psbc` bundles decode faster sequentially with zero thread-spawn
/// overhead).
#[cfg(not(target_arch = "wasm32"))]
const AUTO_PARALLEL_MIN_PSBC_BYTES: usize = 256 * 1024;

/// Relative LPT scheduling weight of un-precompiled JS/TS source bytes vs `.psbc` bytes when
/// sorting mixed batches for [`compile_batch_parallel`].
#[cfg(not(target_arch = "wasm32"))]
const SOURCE_TO_PSBC_WEIGHT: usize = 32;

impl Sources {
    /// Precompiles every `.js`, `.jsx`, `.ts`, and `.tsx` file off-thread into [`psychoscript::CompiledModule`]s,
    /// decoding attached `.psbc` bytecode directly when present.
    /// Runs safely on any thread and fans out across CPU cores on native targets for large bundles.
    pub fn compile(&self) -> Result<Compiled, ScriptError> {
        self.compile_bundle(None, Some(ParallelMode::Auto))
    }

    /// Like [`Sources::compile`], reusing compiled bytecode for unchanged modules from `previous`.
    pub fn compile_from(&self, previous: &Compiled) -> Result<Compiled, ScriptError> {
        self.compile_bundle(Some(previous), Some(ParallelMode::Auto))
    }

    /// Precompiles (or decodes `.psbc` for) every uncached script module in parallel across
    /// available CPU cores using `std::thread::scope` (falling back to sequential execution on
    /// `wasm32`).
    pub fn compile_parallel(&self) -> Result<Compiled, ScriptError> {
        self.compile_bundle(None, Some(ParallelMode::Force))
    }

    /// Like [`Sources::compile_parallel`], reusing unchanged modules from `previous`.
    pub fn compile_parallel_from(&self, previous: &Compiled) -> Result<Compiled, ScriptError> {
        self.compile_bundle(Some(previous), Some(ParallelMode::Force))
    }

    /// Compiles (or decodes `.psbc` for) only the entry module immediately and defers non-entry
    /// script modules until their first `require()`. Each module's compiled bytecode is cached
    /// inside an `Arc` shared across all clones and [`Compiled::with_entry`] views of the returned
    /// bundle.
    pub fn compile_lazy(&self) -> Result<Compiled, ScriptError> {
        self.compile_bundle(None, None)
    }

    /// Like [`Sources::compile_lazy`], reusing unchanged module slots (compiled or lazy) from `previous`.
    pub fn compile_lazy_from(&self, previous: &Compiled) -> Result<Compiled, ScriptError> {
        self.compile_bundle(Some(previous), None)
    }

    fn compile_bundle(
        &self,
        previous: Option<&Compiled>,
        eager_mode: Option<ParallelMode>,
    ) -> Result<Compiled, ScriptError> {
        let entry = self.entry_path();
        if !self.files.contains_key(entry) && !self.psbc.contains_key(entry) {
            return Err(missing_module(entry));
        }
        let eager = eager_mode.is_some();
        let (mut modules, mut json_files) = (BTreeMap::new(), BTreeMap::new());
        let mut pending: Vec<PendingModule<'_>> = if eager && previous.is_none() {
            Vec::with_capacity(self.files.len().max(self.psbc.len()))
        } else {
            Vec::new()
        };
        let (mut pending_source_bytes, mut pending_psbc_bytes) = (0usize, 0usize);

        for path in self.paths() {
            if path.ends_with(".json") {
                if let Some(source) = self.files.get(path) {
                    json_files.insert(path.to_owned(), source.clone());
                }
                continue;
            }
            if !is_script_path(path) {
                continue;
            }
            let (source, psbc) = (self.files.get(path), self.psbc.get(path));
            if let Some(same) = previous
                .and_then(|p| p.slot(path))
                .filter(|m| m.matches_inputs(source, psbc) && (!eager || m.is_cached()))
            {
                if eager {
                    // Propagate cached syntax error if any, otherwise reuse compiled slot directly.
                    same.get_or_compile()?;
                }
                modules.insert(path.to_owned(), same.clone());
                continue;
            }
            if eager {
                if let Some(bytes) = psbc {
                    pending_psbc_bytes += bytes.len();
                } else if let Some(src) = source {
                    pending_source_bytes += src.len();
                }
                pending.push(PendingModule { path, source, psbc });
            } else {
                let slot = ModuleSlot::lazy(path.to_owned(), source.cloned(), psbc.cloned());
                modules.insert(path.to_owned(), Arc::new(slot));
            }
        }

        if let Some(mode) = eager_mode {
            let compiled_batch = match mode {
                ParallelMode::Force if pending.len() >= 2 => compile_batch_parallel(&pending)?,
                #[cfg(not(target_arch = "wasm32"))]
                ParallelMode::Auto
                    if pending.len() >= 2
                        && (pending_source_bytes >= AUTO_PARALLEL_MIN_SOURCE_BYTES
                            || pending_psbc_bytes >= AUTO_PARALLEL_MIN_PSBC_BYTES) =>
                {
                    compile_batch_parallel(&pending)?
                }
                _ => {
                    let _ = (pending_source_bytes, pending_psbc_bytes);
                    compile_batch_sequential(&pending)?
                }
            };
            modules.extend(compiled_batch);
        } else if let Some(entry_slot) = modules.get(entry) {
            entry_slot.get_or_compile()?;
        }

        Ok(Compiled::new(
            modules,
            json_files,
            self.folder.clone(),
            entry.to_owned(),
        ))
    }
}

#[derive(Clone, Copy)]
enum ParallelMode {
    Auto,
    Force,
}

#[derive(Clone, Copy)]
struct PendingModule<'a> {
    path: &'a str,
    source: Option<&'a Arc<str>>,
    psbc: Option<&'a PsbcBytes>,
}

impl PendingModule<'_> {
    #[cfg(not(target_arch = "wasm32"))]
    fn schedule_weight(&self) -> usize {
        match (self.psbc, self.source) {
            (Some(bytes), _) => bytes.len(),
            (None, Some(src)) => src.len().saturating_mul(SOURCE_TO_PSBC_WEIGHT),
            (None, None) => 0,
        }
    }

    fn build_slot(&self) -> Result<Arc<ModuleSlot>, ScriptError> {
        let compiled = decode_or_compile(
            self.path,
            self.source.map(|s| &**s),
            self.psbc.map(PsbcBytes::as_slice),
        )?;
        Ok(Arc::new(ModuleSlot::precompiled(
            self.path.to_owned(),
            self.source.cloned(),
            self.psbc.cloned(),
            compiled,
        )))
    }
}

fn compile_batch_sequential(
    pending: &[PendingModule<'_>],
) -> Result<Vec<(String, Arc<ModuleSlot>)>, ScriptError> {
    pending
        .iter()
        .map(|item| Ok((item.path.to_owned(), item.build_slot()?)))
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn compile_batch_parallel(
    pending: &[PendingModule<'_>],
) -> Result<Vec<(String, Arc<ModuleSlot>)>, ScriptError> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(pending.len());
    if workers <= 1 {
        return compile_batch_sequential(pending);
    }

    // Longest-processing-time-first dispatch keeps large entry files from tail-stalling.
    let mut order: Vec<usize> = (0..pending.len()).collect();
    order.sort_unstable_by(|&a, &b| {
        pending[b]
            .schedule_weight()
            .cmp(&pending[a].schedule_weight())
    });

    let next = AtomicUsize::new(0);
    let (order_ref, next_ref) = (&order, &next);

    type WorkerItem = (usize, Result<Arc<ModuleSlot>, ScriptError>);
    let run_worker = || -> Vec<WorkerItem> {
        let mut local = Vec::with_capacity(pending.len().div_ceil(workers));
        loop {
            let slot = next_ref.fetch_add(1, Ordering::Relaxed);
            if slot >= order_ref.len() {
                break;
            }
            let idx = order_ref[slot];
            local.push((idx, pending[idx].build_slot()));
        }
        local
    };

    let mut per_worker: Vec<Vec<WorkerItem>> = Vec::with_capacity(workers);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (1..workers).map(|_| scope.spawn(run_worker)).collect();
        per_worker.push(run_worker());
        per_worker.extend(handles.into_iter().filter_map(|h| h.join().ok()));
    });

    // Reassemble in original sorted path order so diagnostics remain deterministic.
    let mut results: Vec<Option<Result<Arc<ModuleSlot>, ScriptError>>> =
        (0..pending.len()).map(|_| None).collect();
    for (idx, res) in per_worker.into_iter().flatten() {
        results[idx] = Some(res);
    }
    results
        .into_iter()
        .enumerate()
        .map(|(idx, item)| {
            let slot = item.unwrap_or_else(|| pending[idx].build_slot())?;
            Ok((pending[idx].path.to_owned(), slot))
        })
        .collect()
}

#[cfg(target_arch = "wasm32")]
fn compile_batch_parallel(
    pending: &[PendingModule<'_>],
) -> Result<Vec<(String, Arc<ModuleSlot>)>, ScriptError> {
    compile_batch_sequential(pending)
}
