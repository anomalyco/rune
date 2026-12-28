//! Native (and non-browser `wasm32`) `wasmi` host executing vendored `vendor/highlights.wasm`
//! directly without compiling `src/generated_highlights.rs.inc`.
//!
//! - Enabled opt-in via `--no-default-features --features wasmi` (or compiled alongside
//!   `generated` under `#[cfg(test)]` for parity verification).
//! - Lazily validates and caches one shared `(Engine, Module, Linker)` in a `OnceLock` with
//!   `wasmi`'s `simd` proposal enabled (`highlights.wasm` uses `v128` / `i8x16`) and default
//!   lazy per-function bytecode translation.
//! - Instantiates a fresh, isolated `Store` and `Instance` per [`Wasm`] (matching `wasm_host.rs`
//!   because `highlights.wasm` tracks its live allocator init in global 83), enforces a `16 MiB`
//!   linear-memory cap via `StoreLimitsBuilder`, refills instruction fuel before every guest call,
//!   and zeros disabled embedded fence aliases via [`crate::rt::disable_embedded_aliases`].

use std::sync::OnceLock;

use wasmi::errors::{ErrorKind, FuelError, MemoryError, TableError};
use wasmi::{
    Caller, Config, Engine, Error, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder,
    TrapCode, TypedFunc, WasmParams, WasmResults,
};

use crate::rt::{PAGE, disable_embedded_aliases, fuel_budget, trap};

/// Vendored `@pierre/highlights` WebAssembly binary (397,364 bytes).
static HIGHLIGHTS_WASM: &[u8] = include_bytes!("../vendor/highlights.wasm");

/// Minimum valid WebAssembly binary size: 4-byte `\0asm` magic plus 4-byte version.
const MIN_WASM_BYTES: usize = 8;
/// Defensive upper bound for embedded `highlights.wasm` (4 MiB).
const MAX_WASM_BYTES: usize = 4 * 1024 * 1024;
/// Initial linear memory pages declared by `vendor/highlights.wasm`.
const INITIAL_PAGES: usize = 2;
/// Hard linear-memory cap per `Wasm` instance (16 MiB), matching `rune-kit-core`'s math sandbox.
const MAX_LINEAR_MEMORY: usize = 16 * 1024 * 1024;
/// Hard table-element cap per `Wasm` instance (`highlights.wasm` declares 191 funcref slots).
const MAX_TABLE_ELEMENTS: usize = 1024;
/// Maximum call-stack recursion depth inside `wasmi`.
const MAX_RECURSION_DEPTH: usize = 512;
/// Maximum value-stack height in bytes inside `wasmi` (512 KiB).
const MAX_STACK_HEIGHT: usize = 512 * 1024;
/// Multiplier converting `rt::fuel_budget` (one tick per function entry or loop iteration in the
/// pre-translated backend) into `wasmi` fuel (one unit per IR instruction).
const WASMI_FUEL_SCALE: u64 = 16;

struct HostState {
    limits: StoreLimits,
    memory: Option<Memory>,
}

struct CompiledModule {
    engine: Engine,
    module: Module,
    linker: Linker<HostState>,
}

static MODULE: OnceLock<Option<CompiledModule>> = OnceLock::new();

fn compile_module() -> Option<CompiledModule> {
    if HIGHLIGHTS_WASM.len() < MIN_WASM_BYTES
        || HIGHLIGHTS_WASM.len() > MAX_WASM_BYTES
        || !HIGHLIGHTS_WASM.starts_with(b"\0asm")
    {
        return None;
    }
    let mut cfg = Config::default();
    cfg.consume_fuel(true);
    cfg.wasm_simd(true);
    cfg.set_max_recursion_depth(MAX_RECURSION_DEPTH);
    cfg.set_max_stack_height(MAX_STACK_HEIGHT);
    cfg.set_max_cached_stacks(1);

    let engine = Engine::new(&cfg);
    let module = Module::new(&engine, HIGHLIGHTS_WASM).ok()?;
    let mut linker = Linker::<HostState>::new(&engine);
    linker
        .func_wrap(
            "env",
            "is_id_start",
            |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> i32 {
                let Some(memory) = caller.data().memory else {
                    return 0;
                };
                crate::env::is_id_start(memory.data_mut(&mut caller), ptr, len)
            },
        )
        .ok()?;
    linker
        .func_wrap(
            "env",
            "is_id_continue",
            |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> i32 {
                let Some(memory) = caller.data().memory else {
                    return 0;
                };
                crate::env::is_id_continue(memory.data_mut(&mut caller), ptr, len)
            },
        )
        .ok()?;
    linker
        .func_wrap(
            "env",
            "fence_language",
            |_caller: Caller<'_, HostState>, ptr: i32, len: i32| -> i32 {
                crate::env::fence_language(&mut [], ptr, len)
            },
        )
        .ok()?;
    linker
        .func_wrap(
            "env",
            "fence_lex",
            |_caller: Caller<'_, HostState>,
             lang: i32,
             from: i32,
             to: i32,
             reset: i32,
             state: i32,
             out: i32|
             -> i32 {
                crate::env::fence_lex(&mut [], lang, from, to, reset, state, out)
            },
        )
        .ok()?;
    linker
        .func_wrap(
            "env",
            "lex_line",
            |_caller: Caller<'_, HostState>,
             ptr: i32,
             len: i32,
             reset: i32,
             state: i32,
             state_len: i32|
             -> i32 {
                crate::env::lex_line(&mut [], ptr, len, reset, state, state_len)
            },
        )
        .ok()?;

    Some(CompiledModule {
        engine,
        module,
        linker,
    })
}

fn default_fuel_budget(mem_len: usize) -> u64 {
    u64::try_from(fuel_budget(mem_len))
        .unwrap_or(0)
        .saturating_mul(WASMI_FUEL_SCALE)
}

fn call_fuel_budget(mem_len: usize) -> u64 {
    #[cfg(test)]
    if let Some(fuel) = crate::rt::FUEL_OVERRIDE_FOR_TEST.get() {
        return u64::try_from(fuel).unwrap_or(0);
    }
    default_fuel_budget(mem_len)
}

fn is_out_of_fuel(err: &Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::TrapCode(TrapCode::OutOfFuel)
            | ErrorKind::Memory(MemoryError::OutOfFuel { .. })
            | ErrorKind::Table(TableError::OutOfFuel { .. })
            | ErrorKind::Fuel(FuelError::OutOfFuel { .. })
    )
}

/// One isolated `wasmi` instance of `vendor/highlights.wasm`.
pub(crate) struct Wasm {
    store: Store<HostState>,
    memory: Memory,
    input_ptr: usize,
    highlight: TypedFunc<(), ()>,
    live_stage: TypedFunc<i32, i32>,
    live_init_doc: TypedFunc<(i32, i32, i32), ()>,
    live_apply_edits: TypedFunc<(i32, i32), ()>,
    live_run: TypedFunc<(i32, i32, i32), i32>,
    live_line_count: TypedFunc<(), i32>,
    live_line_len: TypedFunc<i32, i32>,
    live_line_byte_len: TypedFunc<i32, i32>,
    live_line_text_ptr: TypedFunc<i32, i32>,
    live_line_flags: TypedFunc<i32, i32>,
    live_line_tok_ptr: TypedFunc<i32, i32>,
    live_line_tok_count: TypedFunc<i32, i32>,
    live_changes_ptr: TypedFunc<(), i32>,
    live_stats: TypedFunc<i32, i32>,
    out_of_fuel: bool,
    poisoned: bool,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send::<Wasm>();
    assert_send_sync::<CompiledModule>();
};

impl Wasm {
    /// Instantiates a fresh, alias-patched `wasmi` instance of `vendor/highlights.wasm`,
    /// panicking if the embedded module fails validation, instantiation, or alias-table patching.
    pub(crate) fn new_patched() -> Self {
        Self::try_new().expect("highlights: failed to initialize vendored highlights.wasm in wasmi")
    }

    /// Instantiates a fresh, memory-isolated, alias-patched `wasmi` instance of
    /// `vendor/highlights.wasm`.
    pub(crate) fn try_new() -> Option<Self> {
        let compiled = MODULE.get_or_init(compile_module).as_ref()?;
        let limits = StoreLimitsBuilder::new()
            .memory_size(MAX_LINEAR_MEMORY)
            .table_elements(MAX_TABLE_ELEMENTS)
            .instances(1)
            .tables(1)
            .memories(1)
            .build();
        let mut store = Store::new(
            &compiled.engine,
            HostState {
                limits,
                memory: None,
            },
        );
        store.limiter(|state| &mut state.limits);
        // Ignore `FUEL_OVERRIDE_FOR_TEST` during instantiation so fuel-exhaustion tests always
        // reach the exported entry point inside `catch_unwind`.
        store
            .set_fuel(default_fuel_budget(INITIAL_PAGES * PAGE))
            .ok()?;
        let instance = compiled
            .linker
            .instantiate_and_start(&mut store, &compiled.module)
            .ok()?;
        let memory = instance.get_memory(&store, "memory")?;
        if !disable_embedded_aliases(memory.data_mut(&mut store)) {
            return None;
        }
        store.data_mut().memory = Some(memory);
        let input_ptr = instance.get_global(&store, "inputPtr")?.get(&store).i32()? as u32 as usize;

        Some(Self {
            highlight: instance.get_typed_func(&store, "highlight").ok()?,
            live_stage: instance.get_typed_func(&store, "liveStage").ok()?,
            live_init_doc: instance.get_typed_func(&store, "liveInitDoc").ok()?,
            live_apply_edits: instance.get_typed_func(&store, "liveApplyEdits").ok()?,
            live_run: instance.get_typed_func(&store, "liveRun").ok()?,
            live_line_count: instance.get_typed_func(&store, "liveLineCount").ok()?,
            live_line_len: instance.get_typed_func(&store, "liveLineLen").ok()?,
            live_line_byte_len: instance.get_typed_func(&store, "liveLineByteLen").ok()?,
            live_line_text_ptr: instance.get_typed_func(&store, "liveLineTextPtr").ok()?,
            live_line_flags: instance.get_typed_func(&store, "liveLineFlags").ok()?,
            live_line_tok_ptr: instance.get_typed_func(&store, "liveLineTokPtr").ok()?,
            live_line_tok_count: instance.get_typed_func(&store, "liveLineTokCount").ok()?,
            live_changes_ptr: instance.get_typed_func(&store, "liveChangesPtr").ok()?,
            live_stats: instance.get_typed_func(&store, "liveStats").ok()?,
            store,
            memory,
            input_ptr,
            out_of_fuel: false,
            poisoned: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn input_ptr(&self) -> usize {
        self.input_ptr
    }

    fn trap_poisoned(&mut self) -> ! {
        self.poisoned = true;
        trap()
    }

    fn invoke<P: WasmParams, R: WasmResults>(&mut self, func: TypedFunc<P, R>, params: P) -> R {
        if self.poisoned {
            trap();
        }
        self.out_of_fuel = false;
        let budget = call_fuel_budget(self.memory.data_size(&self.store));
        if self.store.set_fuel(budget).is_err() {
            self.trap_poisoned();
        }
        match func.call(&mut self.store, params) {
            Ok(value) => value,
            Err(err) => {
                self.out_of_fuel = is_out_of_fuel(&err);
                self.trap_poisoned();
            }
        }
    }

    /// True right after a call trapped because it ran out of fuel (until the next call refuels).
    #[inline]
    pub(crate) fn out_of_fuel(&self) -> bool {
        self.out_of_fuel
    }

    /// Current linear memory size in bytes owned by this `wasmi` instance.
    #[inline]
    pub(crate) fn memory_bytes(&self) -> usize {
        self.memory.data_size(&self.store)
    }

    /// Rust-heap bytes owned by this instance's linear memory (`wasmi` stores linear memory on the
    /// Rust heap, unlike browser `WebAssembly.Memory`).
    #[inline]
    pub(crate) fn rust_heap_bytes(&self) -> usize {
        self.memory_bytes()
    }

    pub(crate) fn write_staged(&mut self, ptr: usize, bytes: &[u8]) {
        if self.poisoned {
            trap();
        }
        let Some(end) = ptr.checked_add(bytes.len()) else {
            self.trap_poisoned();
        };
        if end > self.memory.data_size(&self.store) {
            self.trap_poisoned();
        }
        let Some(dst) = self.memory.data_mut(&mut self.store).get_mut(ptr..end) else {
            self.trap_poisoned();
        };
        dst.copy_from_slice(bytes);
    }

    pub(crate) fn stage_slice_mut(&mut self, ptr: usize, len: usize) -> &mut [u8] {
        if self.poisoned {
            trap();
        }
        let Some(end) = ptr.checked_add(len) else {
            self.trap_poisoned();
        };
        if end > self.memory.data_size(&self.store) {
            self.trap_poisoned();
        }
        let Some(slice) = self.memory.data_mut(&mut self.store).get_mut(ptr..end) else {
            trap();
        };
        slice
    }

    #[inline]
    pub(crate) fn commit_staged(&mut self, _ptr: usize, _len: usize) {}

    pub(crate) fn read_guest(&mut self, start: usize, len: usize) -> Option<&[u8]> {
        if self.poisoned {
            return None;
        }
        let end = start.checked_add(len)?;
        self.memory.data(&self.store).get(start..end)
    }

    pub(crate) fn read_guest_fixed<const N: usize>(&self, start: usize) -> Option<[u8; N]> {
        if self.poisoned {
            return None;
        }
        let end = start.checked_add(N)?;
        let slice = self.memory.data(&self.store).get(start..end)?;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Some(out)
    }

    pub(crate) fn read_line_bytes(&mut self, ptr: usize, len: usize) -> Option<&[u8]> {
        self.read_guest(ptr, len)
    }

    pub(crate) fn read_line_and_tokens(
        &mut self,
        text_ptr: usize,
        text_len: usize,
        tok_ptr: usize,
        tok_len: usize,
    ) -> Option<(&[u8], &[u8])> {
        if self.poisoned {
            return None;
        }
        let text_end = text_ptr.checked_add(text_len)?;
        let tok_end = tok_ptr.checked_add(tok_len)?;
        let mem = self.memory.data(&self.store);
        Some((mem.get(text_ptr..text_end)?, mem.get(tok_ptr..tok_end)?))
    }

    pub(crate) fn highlight_records(&mut self, lang: crate::Lang, src: &str) -> &[u8] {
        if self.poisoned
            || lang.0 == 0
            || lang.is_disabled()
            || (lang.0 as usize) >= crate::langs::NAME_COUNT
        {
            trap();
        }
        let input = self.input_ptr;
        let len = src.len();
        let Ok(len_u32) = u32::try_from(len) else {
            self.trap_poisoned();
        };
        let Some(need) = input
            .checked_add(len)
            .and_then(|n| n.checked_add(crate::SLACK))
            .and_then(|n| n.div_ceil(PAGE).checked_mul(PAGE))
        else {
            self.trap_poisoned();
        };
        if need > MAX_LINEAR_MEMORY {
            self.trap_poisoned();
        }
        let cur = self.memory.data_size(&self.store);
        if cur < need {
            let extra_pages = (need - cur).div_ceil(PAGE);
            if self
                .memory
                .grow(&mut self.store, extra_pages as u64)
                .is_err()
            {
                self.trap_poisoned();
            }
        }
        {
            let mem = self.memory.data_mut(&mut self.store);
            mem[input..input + len].copy_from_slice(src.as_bytes());
            mem[input + len] = 0;
            mem[0] = lang.0;
            mem[1] = crate::RECORDS;
            mem[2..6].copy_from_slice(&len_u32.to_le_bytes());
        }
        self.invoke(self.highlight, ());
        let bounds = {
            let mem = self.memory.data(&self.store);
            let word = |at: usize| -> Option<usize> {
                let s = mem.get(at..at + 4)?;
                Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize)
            };
            word(6)
                .zip(word(10))
                .and_then(|(at, n)| at.checked_add(n).map(|end| (at, end)))
                .filter(|&(_, end)| end <= mem.len())
        };
        let Some((at, end)) = bounds else {
            self.trap_poisoned();
        };
        &self.memory.data(&self.store)[at..end]
    }

    pub(crate) fn live_stage(&mut self, a0: i32) -> i32 {
        self.invoke(self.live_stage, a0)
    }

    pub(crate) fn live_init_doc(&mut self, a0: i32, a1: i32, a2: i32) {
        if !u8::try_from(a2).is_ok_and(|id| {
            id != 0
                && !crate::is_disabled_lang_id(id)
                && (id as usize) < crate::langs::NAME_COUNT
        }) {
            trap();
        }
        self.invoke(self.live_init_doc, (a0, a1, a2));
    }

    pub(crate) fn live_apply_edits(&mut self, a0: i32, a1: i32) {
        self.invoke(self.live_apply_edits, (a0, a1));
    }

    pub(crate) fn live_run(&mut self, a0: i32, a1: i32, a2: i32) -> i32 {
        self.invoke(self.live_run, (a0, a1, a2))
    }

    pub(crate) fn live_line_count(&mut self) -> i32 {
        self.invoke(self.live_line_count, ())
    }

    pub(crate) fn live_line_len(&mut self, a0: i32) -> i32 {
        self.invoke(self.live_line_len, a0)
    }

    pub(crate) fn live_line_byte_len(&mut self, a0: i32) -> i32 {
        self.invoke(self.live_line_byte_len, a0)
    }

    pub(crate) fn live_line_text_ptr(&mut self, a0: i32) -> i32 {
        self.invoke(self.live_line_text_ptr, a0)
    }

    pub(crate) fn live_line_flags(&mut self, a0: i32) -> i32 {
        self.invoke(self.live_line_flags, a0)
    }

    pub(crate) fn live_line_tok_ptr(&mut self, a0: i32) -> i32 {
        self.invoke(self.live_line_tok_ptr, a0)
    }

    pub(crate) fn live_line_tok_count(&mut self, a0: i32) -> i32 {
        self.invoke(self.live_line_tok_count, a0)
    }

    pub(crate) fn live_changes_ptr(&mut self) -> i32 {
        self.invoke(self.live_changes_ptr, ())
    }

    pub(crate) fn live_stats(&mut self, a0: i32) -> i32 {
        self.invoke(self.live_stats, a0)
    }
}
