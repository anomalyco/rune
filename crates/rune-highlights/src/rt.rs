//! What the translated module calls: little-endian memory access, `memory.grow`, `memory.copy`
//! and `memory.fill`, and the `i8x16` lanes. A trap (an access out of bounds, an
//! `unreachable`) panics, which [`Highlighter`](crate::Highlighter) turns into no highlights.

/// WebAssembly's page size.
pub const PAGE: usize = 65536;

#[cold]
#[inline(never)]
pub fn trap() -> ! {
    panic!("highlights: wasm trap")
}

/// Fuel every entry point starts with regardless of size.
pub(crate) const FUEL_BASE: i64 = 1 << 22;
/// Fuel per byte of linear memory (which always holds the whole input).
pub(crate) const FUEL_PER_BYTE: i64 = 32;

/// The fuel budget of one call into `highlights.wasm` whose linear memory is `mem_len` bytes:
/// one unit per function entry or loop iteration. Linear memory always holds the call's entire
/// input, so the budget grows with the input.
#[inline]
pub(crate) const fn fuel_budget(mem_len: usize) -> i64 {
    FUEL_BASE.saturating_add(FUEL_PER_BYTE.saturating_mul(mem_len as i64))
}

#[cfg(test)]
thread_local! {
    /// Replaces [`fuel_budget`] on this thread while set, so tests can run a call on a small budget.
    pub(crate) static FUEL_OVERRIDE_FOR_TEST: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

/// Linear-memory offset of `@pierre/highlights` 0.7.0's embedded fence-alias lookup table
/// (20 little-endian `u16` bucket offsets covering tag lengths `0..19`, where bucket `len`
/// holds `(lang_id: u8, tag: [u8; len])` entries of stride `len + 1`).
///
/// Must match `ALIAS_TABLE_OFFSET` in `src/web.js` (checked by Rust and `web.test.mjs` tests).
pub(crate) const ALIAS_TABLE_OFFSET: usize = 6976;
/// Number of length buckets in the embedded fence-alias table (`0..19`).
const ALIAS_TABLE_BUCKETS: usize = 19;
/// Byte length of the 20-entry `u16` header (`(19 + 1) * 2`).
const ALIAS_TABLE_HEADER_LEN: usize = (ALIAS_TABLE_BUCKETS + 1) * 2;
/// Total byte length of the embedded fence-alias table (`header[19]`).
///
/// Must match `ALIAS_TABLE_LEN` in `src/web.js` (checked by Rust and `web.test.mjs` tests).
pub(crate) const ALIAS_TABLE_LEN: usize = 2698;
/// Expected `(lang_id, tag)` entries disabled in `@pierre/highlights` 0.7.0's embedded alias table.
const EXPECTED_DISABLED_ENTRIES: [(u8, &[u8]); 6] = [
    (9, b"adoc"),
    (9, b"asciidoc"),
    (80, b"imba"),
    (105, b"marko"),
    (143, b"rst"),
    (143, b"restructuredtext"),
];

/// Validates `@pierre/highlights` 0.7.0's embedded fence-alias table and returns each expected
/// disabled entry's table offset indexed by its slot in [`EXPECTED_DISABLED_ENTRIES`], or `None`
/// on any structural error, unexpected disabled ID, duplicate, or missing entry.
fn find_disabled_alias_offsets(table: &[u8]) -> Option<[usize; EXPECTED_DISABLED_ENTRIES.len()]> {
    if table.len() < ALIAS_TABLE_LEN {
        return None;
    }
    let first = u16::from_le_bytes([table[0], table[1]]) as usize;
    let last =
        u16::from_le_bytes([table[ALIAS_TABLE_HEADER_LEN - 2], table[ALIAS_TABLE_HEADER_LEN - 1]])
            as usize;
    if first != ALIAS_TABLE_HEADER_LEN || last != ALIAS_TABLE_LEN {
        return None;
    }
    let mut targets = [0usize; EXPECTED_DISABLED_ENTRIES.len()];
    let mut seen = [false; EXPECTED_DISABLED_ENTRIES.len()];
    let mut count = 0usize;
    for len in 0..ALIAS_TABLE_BUCKETS {
        let s_off = len * 2;
        let start = u16::from_le_bytes([table[s_off], table[s_off + 1]]) as usize;
        let end = u16::from_le_bytes([table[s_off + 2], table[s_off + 3]]) as usize;
        let stride = len + 1;
        if end < start || end > ALIAS_TABLE_LEN || (end - start) % stride != 0 {
            return None;
        }
        let mut off = start;
        while off < end {
            let id = table[off];
            if crate::is_disabled_lang_id(id) {
                let tag = &table[off + 1..off + stride];
                let slot = EXPECTED_DISABLED_ENTRIES
                    .iter()
                    .position(|&(exp_id, exp_tag)| exp_id == id && exp_tag == tag)?;
                if seen[slot] {
                    return None;
                }
                seen[slot] = true;
                targets[slot] = off;
                count += 1;
            }
            off += stride;
        }
    }
    (count == EXPECTED_DISABLED_ENTRIES.len()).then_some(targets)
}

/// Validates and zeros the exact expected disabled entries in a table slice starting at
/// [`ALIAS_TABLE_OFFSET`]. Returns `false` without mutating `table` on any mismatch.
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test, all(feature = "wasmi", not(feature = "generated"))))]
#[must_use]
pub(crate) fn disable_embedded_aliases_in_table(table: &mut [u8]) -> bool {
    let Some(targets) = find_disabled_alias_offsets(table) else { return false };
    for off in targets {
        table[off] = 0;
    }
    true
}

/// Validates and zeros disabled embedded alias IDs inside a full Wasm linear-memory buffer starting
/// at byte `0`. Returns `false` without mutating `mem` on any mismatch.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), any(test, all(feature = "wasmi", not(feature = "generated")))))]
#[must_use]
pub(crate) fn disable_embedded_aliases(mem: &mut [u8]) -> bool {
    let Some(table) = mem.get_mut(ALIAS_TABLE_OFFSET..ALIAS_TABLE_OFFSET + ALIAS_TABLE_LEN) else { return false };
    disable_embedded_aliases_in_table(table)
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "generated"))]
pub use native_rt::{V128, bitmask, lanes, map2};

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "generated"))]
mod native_rt {
    use super::{PAGE, trap};

    pub type V128 = [u8; 16];

    /// Pages a module may grow to (wasm32's 4 GiB).
    const MAX_PAGES: usize = 65536;

    /// Verified disabled-entry offsets for the compiled-in `DATA_BYTES` alias table
    /// (used solely by `Wasm::new_patched` on freshly copied immutable linear memory).
    static VERIFIED_DISABLED_OFFSETS: std::sync::OnceLock<[usize; super::EXPECTED_DISABLED_ENTRIES.len()]> =
        std::sync::OnceLock::new();

    fn disable_cached_embedded_aliases(mem: &mut [u8]) -> bool {
        let (hdr, len) = (super::ALIAS_TABLE_HEADER_LEN, super::ALIAS_TABLE_LEN);
        let Some(table) = mem.get_mut(super::ALIAS_TABLE_OFFSET..super::ALIAS_TABLE_OFFSET + len) else { return false };
        let offsets = if let Some(&cached) = VERIFIED_DISABLED_OFFSETS.get()
            && u16::from_le_bytes([table[0], table[1]]) as usize == hdr
            && u16::from_le_bytes([table[hdr - 2], table[hdr - 1]]) as usize == len
            && cached.iter().zip(super::EXPECTED_DISABLED_ENTRIES.iter()).all(|(&off, &(id, tag))| {
                off.checked_add(1 + tag.len()).is_some_and(|end| {
                    off >= hdr && end <= len && table[off] == id && table.get(off + 1..end) == Some(tag)
                })
            }) {
            cached
        } else {
            let Some(found) = super::find_disabled_alias_offsets(table) else { return false };
            if *VERIFIED_DISABLED_OFFSETS.get_or_init(|| found) != found { return false; }
            found
        };
        for off in offsets {
            table[off] = 0;
        }
        true
    }

    #[inline(always)]
    pub fn bitmask(v: V128) -> i32 {
        v.iter()
            .enumerate()
            .fold(0, |r, (i, b)| r | (((b >> 7) as i32) << i))
    }

    #[inline(always)]
    pub fn lanes(a: V128, b: V128, f: impl Fn(u8, u8) -> bool) -> V128 {
        std::array::from_fn(|i| if f(a[i], b[i]) { 0xff } else { 0 })
    }

    #[inline(always)]
    pub fn map2(a: V128, b: V128, f: impl Fn(u8, u8) -> u8) -> V128 {
        std::array::from_fn(|i| f(a[i], b[i]))
    }

    #[cold]
    #[inline(never)]
    fn out_of_fuel() -> ! {
        trap()
    }

    #[inline(always)]
    fn at(addr: i32, offset: u64) -> usize {
        usize::try_from(offset)
            .ok()
            .and_then(|off| (addr as u32 as usize).checked_add(off))
            .unwrap_or_else(|| trap())
    }

    /// `N` bytes of memory at `at`. Out of bounds traps: one cold call per access rather than an
    /// inlined panic with its own location, which would double the code's size.
    #[inline(always)]
    fn read<const N: usize>(mem: &[u8], at: usize) -> [u8; N] {
        let end = at.checked_add(N).unwrap_or_else(|| trap());
        let mut b = [0u8; N];
        b.copy_from_slice(mem.get(at..end).unwrap_or_else(|| trap()));
        b
    }

    #[inline(always)]
    fn write<const N: usize>(mem: &mut [u8], at: usize, v: [u8; N]) {
        let end = at.checked_add(N).unwrap_or_else(|| trap());
        mem.get_mut(at..end)
            .unwrap_or_else(|| trap())
            .copy_from_slice(&v);
    }

    impl crate::Wasm {
        /// Spends one unit of fuel: called by the translated code at every function entry and loop
        /// iteration. Traps once the budget [`refuel`](Self::refuel) set is spent.
        #[inline(always)]
        pub fn tick(&mut self) {
            self.fuel -= 1;
            if self.fuel < 0 {
                out_of_fuel();
            }
        }

        /// Refills the fuel budget from the current linear memory size; called by every exported
        /// entry point before it runs.
        #[inline(always)]
        pub fn refuel(&mut self) {
            self.fuel = super::fuel_budget(self.mem.len());
            #[cfg(test)]
            if let Some(fuel) = super::FUEL_OVERRIDE_FOR_TEST.get() {
                self.fuel = fuel;
            }
        }

        /// True right after a call trapped because it ran out of fuel (until the next entry point
        /// refuels).
        #[inline(always)]
        pub(crate) fn out_of_fuel(&self) -> bool {
            self.fuel < 0
        }

        pub(crate) fn new_patched() -> Self {
            let mut wasm = Self::new();
            assert!(
                disable_cached_embedded_aliases(&mut wasm.mem),
                "highlights: embedded alias table layout mismatch"
            );
            wasm
        }

        #[inline(always)]
        pub fn ld8u(&self, a: i32, off: u64) -> i32 {
            read::<1>(&self.mem, at(a, off))[0] as i32
        }

        #[inline(always)]
        pub fn ld16u(&self, a: i32, off: u64) -> i32 {
            u16::from_le_bytes(read(&self.mem, at(a, off))) as i32
        }

        #[inline(always)]
        pub fn ld16s(&self, a: i32, off: u64) -> i32 {
            i16::from_le_bytes(read(&self.mem, at(a, off))) as i32
        }

        #[inline(always)]
        pub fn ld32(&self, a: i32, off: u64) -> i32 {
            i32::from_le_bytes(read(&self.mem, at(a, off)))
        }

        #[inline(always)]
        pub fn ld64(&self, a: i32, off: u64) -> i64 {
            i64::from_le_bytes(read(&self.mem, at(a, off)))
        }

        #[inline(always)]
        pub fn ld128(&self, a: i32, off: u64) -> V128 {
            read(&self.mem, at(a, off))
        }

        #[inline(always)]
        pub fn st8(&mut self, a: i32, off: u64, v: i32) {
            write(&mut self.mem, at(a, off), [v as u8]);
        }

        #[inline(always)]
        pub fn st16(&mut self, a: i32, off: u64, v: i32) {
            write(&mut self.mem, at(a, off), (v as u16).to_le_bytes());
        }

        #[inline(always)]
        pub fn st32(&mut self, a: i32, off: u64, v: i32) {
            write(&mut self.mem, at(a, off), v.to_le_bytes());
        }

        #[inline(always)]
        pub fn st64(&mut self, a: i32, off: u64, v: i64) {
            write(&mut self.mem, at(a, off), v.to_le_bytes());
        }

        #[inline(always)]
        pub fn st128(&mut self, a: i32, off: u64, v: V128) {
            write(&mut self.mem, at(a, off), v);
        }

        /// `memory.grow`: the old size in pages, or -1.
        pub fn grow(&mut self, pages: i32) -> i32 {
            let old = self.mem.len() / PAGE;
            let max_pages = MAX_PAGES.min(isize::MAX as usize / PAGE);
            let Some(new) = old.checked_add(pages as u32 as usize) else {
                return -1;
            };
            if new > max_pages {
                return -1;
            }
            let Some(new_bytes) = new.checked_mul(PAGE) else {
                return -1;
            };
            if new_bytes > self.mem.capacity() {
                // Reserve with bounded slack (25%, capped at 2 MiB, page-aligned) instead of Vec's
                // 2x doubling so one extra 64 KiB page on a large file does not double capacity.
                let extra = new_bytes - self.mem.len();
                let slack = ((new_bytes / 4).min(32 * PAGE) / PAGE) * PAGE;
                let max_extra = max_pages
                    .saturating_mul(PAGE)
                    .saturating_sub(self.mem.len());
                let target_extra = extra.saturating_add(slack).min(max_extra);
                if self.mem.try_reserve_exact(target_extra).is_err()
                    && self.mem.try_reserve_exact(extra).is_err()
                {
                    return -1;
                }
            }
            self.mem.resize(new_bytes, 0);
            old as i32
        }

        pub fn copy(&mut self, dst: i32, src: i32, n: i32) {
            let (d, s, n) = (dst as u32 as usize, src as u32 as usize, n as u32 as usize);
            let d_end = d.checked_add(n).unwrap_or_else(|| trap());
            let s_end = s.checked_add(n).unwrap_or_else(|| trap());
            if d_end > self.mem.len() || s_end > self.mem.len() {
                trap();
            }
            self.mem.copy_within(s..s_end, d);
        }

        pub fn fill(&mut self, dst: i32, v: i32, n: i32) {
            let (d, n) = (dst as u32 as usize, n as u32 as usize);
            let end = d.checked_add(n).unwrap_or_else(|| trap());
            self.mem
                .get_mut(d..end)
                .unwrap_or_else(|| trap())
                .fill(v as u8);
        }

        #[inline(always)]
        pub(crate) fn memory_bytes(&self) -> usize {
            self.mem.capacity()
        }

        #[inline(always)]
        pub(crate) fn rust_heap_bytes(&self) -> usize {
            self.mem.capacity()
        }

        #[inline(always)]
        pub(crate) fn write_staged(&mut self, ptr: usize, bytes: &[u8]) {
            let end = ptr.checked_add(bytes.len()).unwrap_or_else(|| trap());
            self.mem
                .get_mut(ptr..end)
                .unwrap_or_else(|| trap())
                .copy_from_slice(bytes);
        }

        #[inline(always)]
        pub(crate) fn stage_slice_mut(&mut self, ptr: usize, len: usize) -> &mut [u8] {
            let end = ptr.checked_add(len).unwrap_or_else(|| trap());
            self.mem.get_mut(ptr..end).unwrap_or_else(|| trap())
        }

        #[inline(always)]
        pub(crate) fn commit_staged(&mut self, _ptr: usize, _len: usize) {}

        #[inline(always)]
        pub(crate) fn read_guest(&mut self, start: usize, len: usize) -> Option<&[u8]> {
            let end = start.checked_add(len)?;
            self.mem.get(start..end)
        }

        #[inline(always)]
        pub(crate) fn read_guest_fixed<const N: usize>(&self, start: usize) -> Option<[u8; N]> {
            let end = start.checked_add(N)?;
            let slice = self.mem.get(start..end)?;
            let mut out = [0u8; N];
            out.copy_from_slice(slice);
            Some(out)
        }

        #[inline(always)]
        pub(crate) fn read_line_bytes(&mut self, ptr: usize, len: usize) -> Option<&[u8]> {
            let end = ptr.checked_add(len)?;
            self.mem.get(ptr..end)
        }

        #[inline(always)]
        pub(crate) fn read_line_and_tokens(
            &mut self,
            text_ptr: usize,
            text_len: usize,
            tok_ptr: usize,
            tok_len: usize,
        ) -> Option<(&[u8], &[u8])> {
            let text_end = text_ptr.checked_add(text_len)?;
            let tok_end = tok_ptr.checked_add(tok_len)?;
            let text = self.mem.get(text_ptr..text_end)?;
            let toks = self.mem.get(tok_ptr..tok_end)?;
            Some((text, toks))
        }

        pub(crate) fn highlight_records(&mut self, lang: crate::Lang, src: &str) -> &[u8] {
            if lang.0 == 0 || lang.is_disabled() || (lang.0 as usize) >= crate::langs::NAME_COUNT {
                trap();
            }
            let input = self.input_ptr() as u32 as usize;
            let len = src.len();
            let len_u32 = u32::try_from(len).unwrap_or_else(|_| trap());
            let max_pages = MAX_PAGES.min(isize::MAX as usize / PAGE);
            let pages = input
                .checked_add(len)
                .and_then(|n| n.checked_add(crate::SLACK))
                .map(|n| n.div_ceil(PAGE))
                .unwrap_or_else(|| trap());
            if pages > max_pages {
                trap();
            }
            let need = pages.checked_mul(PAGE).unwrap_or_else(|| trap());
            if self.mem.len() < need {
                let extra = need - self.mem.len();
                if self.mem.try_reserve_exact(extra).is_err() {
                    trap();
                }
                self.mem.resize(need, 0);
            }
            self.mem[input..input + len].copy_from_slice(src.as_bytes());
            self.mem[input + len] = 0;
            self.mem[0] = lang.0;
            self.mem[1] = crate::RECORDS;
            self.mem[2..6].copy_from_slice(&len_u32.to_le_bytes());
            self.highlight();
            let word = |at: usize| {
                u32::from_le_bytes([
                    self.mem[at],
                    self.mem[at + 1],
                    self.mem[at + 2],
                    self.mem[at + 3],
                ]) as usize
            };
            let at = word(6);
            let n = word(10);
            let end = at.checked_add(n).unwrap_or_else(|| trap());
            self.mem.get(at..end).unwrap_or_else(|| trap())
        }
    }
}
