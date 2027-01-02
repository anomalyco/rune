//! Flat backing storage, pooled token runs, and 64-line byte checkpoints for [`super::AutoDoc`].

use crate::auto::{AutoRun, next_line_span};

use super::DocLineState;

use super::super::edit::{ByteLoc, ResolvedEdit, check_byte_in_line};
use super::super::{EditError, LineEnding};

/// Number of lines summarized by each `block_bytes` checkpoint entry.
pub(super) const BLOCK_LINES: usize = 64;

/// Minimum `run_pool` length before dead-run compaction runs.
pub(super) const MIN_COMPACT_POOL: usize = 256;

/// Backing storage for one [`AutoLine`]'s text (excluding its line terminator).
///
/// `Base` always carries `len > 0` so empty lines (such as a trailing empty line after `\n`)
/// never keep the shared initial `base_text` buffer pinned alive.
pub(super) enum LineText {
    /// Sub-slice `off..off + len` into the shared initial `AutoDoc::base_text` buffer.
    Base { off: u32, len: u32 },
    /// Heap-owned text for edited lines, empty lines, or sources exceeding `u32::MAX` bytes.
    Owned(Box<str>),
}

/// Per-line metadata, text handle, lexical states, and slice `(run_off, run_len)` into
/// `AutoDoc::run_pool`.
pub(super) struct AutoLine {
    pub(super) text: LineText,
    pub(super) utf16_len: usize,
    pub(super) run_off: u32,
    pub(super) run_len: u32,
    pub(super) ending: LineEnding,
    pub(super) in_state: DocLineState,
    pub(super) out_state: DocLineState,
    ascii: bool,
    pub(super) tokenized: bool,
    pub(super) dirty: bool,
}

impl AutoLine {
    fn new_dirty_base(off: u32, len: u32, slice: &str, ending: LineEnding) -> Self {
        let (ascii, utf16_len) = text_metrics(slice);
        Self::new_dirty_parts(LineText::Base { off, len }, ascii, utf16_len, ending)
    }

    pub(super) fn new_dirty_owned(text: Box<str>, ending: LineEnding) -> Self {
        let (ascii, utf16_len) = text_metrics(&text);
        Self::new_dirty_parts(LineText::Owned(text), ascii, utf16_len, ending)
    }

    fn new_dirty_parts(text: LineText, ascii: bool, utf16_len: usize, ending: LineEnding) -> Self {
        Self {
            text,
            utf16_len,
            run_off: 0,
            run_len: 0,
            ending,
            in_state: DocLineState::default(),
            out_state: DocLineState::default(),
            ascii,
            tokenized: false,
            dirty: true,
        }
    }

    pub(super) fn new_settled_empty(ending: LineEnding, in_state: DocLineState, out_state: DocLineState) -> Self {
        Self {
            text: LineText::Owned("".into()),
            utf16_len: 0,
            run_off: 0,
            run_len: 0,
            ending,
            in_state,
            out_state,
            ascii: true,
            tokenized: true,
            dirty: false,
        }
    }

    #[inline]
    pub(super) fn is_base(&self) -> bool { matches!(self.text, LineText::Base { .. }) }

    #[inline]
    pub(super) fn text_len(&self) -> usize {
        match &self.text {
            LineText::Base { len, .. } => *len as usize,
            LineText::Owned(s) => s.len(),
        }
    }

    #[inline]
    pub(super) fn total_bytes(&self) -> usize { self.text_len() + self.ending.len_bytes() }

    #[inline]
    pub(super) fn as_str<'a>(&'a self, base_text: &'a str) -> &'a str {
        match &self.text {
            LineText::Base { off, len } => {
                let start = *off as usize;
                &base_text[start..start + *len as usize]
            }
            LineText::Owned(s) => s,
        }
    }

    #[inline]
    pub(super) fn runs<'a>(&self, run_pool: &'a [AutoRun]) -> &'a [AutoRun] {
        if self.run_len == 0 {
            return &[];
        }
        let off = self.run_off as usize;
        &run_pool[off..off + self.run_len as usize]
    }

    #[inline]
    pub(super) fn known_ascii_len(&self) -> Option<usize> { self.ascii.then_some(self.text_len()) }
}

#[inline]
fn text_metrics(text: &str) -> (bool, usize) {
    let ascii = text.is_ascii();
    let utf16_len = if ascii { text.len() } else { text.chars().map(char::len_utf16).sum() };
    (ascii, utf16_len)
}

/// Output of splitting a non-empty initial source string into flat arena lines and checkpoints.
pub(super) struct BuiltLines {
    pub(super) lines: Vec<AutoLine>,
    pub(super) base_text: Box<str>,
    pub(super) base_ref_lines: usize,
    pub(super) owned_text_bytes: usize,
    pub(super) block_bytes: Vec<usize>,
}

pub(super) fn build_lines(src: &str) -> BuiltLines {
    let use_base = u32::try_from(src.len()).is_ok();
    let bytes = src.as_bytes();
    let est_lines = bytes.len() / 40 + 1;
    let mut lines = Vec::with_capacity(est_lines);
    let mut block_bytes = Vec::<usize>::with_capacity(est_lines.div_ceil(BLOCK_LINES));
    let mut base_ref_lines = 0usize;
    let mut owned_text_bytes = 0usize;
    let mut start = 0usize;
    loop {
        let (end, next_start, ending) = next_line_span(bytes, start);
        let slice = &src[start..end];
        let entry = if use_base
            && !slice.is_empty()
            && let (Ok(off), Ok(len)) = (u32::try_from(start), u32::try_from(slice.len()))
        {
            base_ref_lines += 1;
            AutoLine::new_dirty_base(off, len, slice, ending)
        } else {
            owned_text_bytes += slice.len();
            AutoLine::new_dirty_owned(slice.into(), ending)
        };
        if lines.len() % BLOCK_LINES == 0 {
            block_bytes.push(0usize);
        }
        if let Some(last) = block_bytes.last_mut() {
            *last = last.saturating_add(entry.total_bytes());
        }
        lines.push(entry);
        if ending == LineEnding::None {
            break;
        }
        start = next_start;
    }
    let base_text: Box<str> = if base_ref_lines > 0 { src.into() } else { "".into() };
    BuiltLines { lines, base_text, base_ref_lines, owned_text_bytes, block_bytes }
}

/// Accumulator for the general multi-line edit rebuild, keeping byte, base-ref, and live-run
/// counters exact as replaced lines are dropped and untouched lines are moved across.
pub(super) struct LineAcc {
    pub(super) lines: Vec<AutoLine>,
    pub(super) owned_text_bytes: usize,
    pub(super) base_ref_lines: usize,
    pub(super) live_runs: usize,
    pub(super) byte_len: usize,
}

impl LineAcc {
    pub(super) fn with_capacity(cap: usize) -> Self {
        Self {
            lines: Vec::with_capacity(cap),
            owned_text_bytes: 0,
            base_ref_lines: 0,
            live_runs: 0,
            byte_len: 0,
        }
    }

    pub(super) fn push_kept(&mut self, line: AutoLine) {
        if line.is_base() {
            self.base_ref_lines += 1;
        } else {
            self.owned_text_bytes += line.text_len();
        }
        self.live_runs += line.run_len as usize;
        self.byte_len += line.total_bytes();
        self.lines.push(line);
    }

    pub(super) fn push_dirty(&mut self, text: &str, ending: LineEnding) {
        let entry = AutoLine::new_dirty_owned(text.into(), ending);
        self.owned_text_bytes += entry.text_len();
        self.byte_len += entry.total_bytes();
        self.lines.push(entry);
    }
}

/// Returns `true` when every edit in `merged` targets a distinct single line, inserts no line
/// breaks, and does not empty a `Lf` line immediately following a `Cr` line (which coalesces into
/// `Crlf` and removes a line).
pub(super) fn can_apply_single_line_edits(
    lines: &[AutoLine],
    merged: &[ResolvedEdit<'_>],
) -> bool {
    (merged.len() == 1 || merged.windows(2).all(|w| w[0].el < w[1].sl))
        && merged.iter().all(|e| {
            if e.sl != e.el || e.new_text.bytes().any(|b| b == b'\n' || b == b'\r') {
                return false;
            }
            let line = &lines[e.sl];
            !(e.sl > 0
                && e.sc_byte == 0
                && e.ec_byte == line.text_len()
                && e.new_text.is_empty()
                && line.ending == LineEnding::Lf
                && lines[e.sl - 1].ending == LineEnding::Cr)
        })
}

/// Builds the exact-sized replacement string for a single-line edit in one allocation.
pub(super) fn replace_single_line_text(
    old_text: &str,
    sc_byte: usize,
    ec_byte: usize,
    new_text: &str,
) -> Box<str> {
    let prefix = &old_text[..sc_byte];
    let suffix = &old_text[ec_byte..];
    let mut combined = String::with_capacity(prefix.len() + new_text.len() + suffix.len());
    combined.push_str(prefix);
    combined.push_str(new_text);
    combined.push_str(suffix);
    combined.into_boxed_str()
}

pub(super) fn is_noop(lines: &[AutoLine], base_text: &str, e: &ResolvedEdit<'_>) -> bool {
    let removed = if e.sl == e.el {
        e.ec_byte - e.sc_byte
    } else {
        let mut total = (lines[e.sl].text_len() - e.sc_byte) + lines[e.sl].ending.len_bytes();
        for l in &lines[(e.sl + 1)..e.el] {
            total += l.total_bytes();
        }
        total + e.ec_byte
    };
    if removed != e.new_text.len() {
        return false;
    }
    if removed == 0 {
        return true;
    }
    let target = e.new_text.as_bytes();
    let mut offset = 0usize;
    for idx in e.sl..=e.el {
        let l = &lines[idx];
        let a = if idx == e.sl { e.sc_byte } else { 0 };
        let b = if idx == e.el { e.ec_byte } else { l.text_len() };
        let slice = &l.as_str(base_text).as_bytes()[a..b];
        if !target[offset..].starts_with(slice) {
            return false;
        }
        offset += slice.len();
        if idx < e.el {
            let term = l.ending.as_str().as_bytes();
            if !target[offset..].starts_with(term) {
                return false;
            }
            offset += term.len();
        }
    }
    offset == target.len()
}

/// Appends `runs` into `run_pool`, compacting dead runs first if appending would overflow `u32`
/// indices or push `run_pool.len()` past `max(live_runs * 2, MIN_COMPACT_POOL)`.
///
/// The caller must already have subtracted the replaced line's prior `run_len` from `live_runs`
/// and cleared its `(run_off, run_len)` to `(0, 0)`.
pub(super) fn append_runs(
    lines: &mut [AutoLine],
    run_pool: &mut Vec<AutoRun>,
    live_runs: usize,
    runs: &[AutoRun],
) -> (u32, u32) {
    let new_live = live_runs.saturating_add(runs.len());
    let overflows_u32 =
        run_pool.len().checked_add(runs.len()).is_none_or(|end| u32::try_from(end).is_err());
    let bloated =
        run_pool.len().saturating_add(runs.len()) > new_live.saturating_mul(2).max(MIN_COMPACT_POOL);
    if run_pool.len() > live_runs && (overflows_u32 || bloated) {
        compact_run_pool(lines, run_pool, live_runs, runs.len());
    }
    if runs.is_empty() {
        return (0, 0);
    }
    let Ok(off) = u32::try_from(run_pool.len()) else { run_pool_overflow() };
    let Ok(len) = u32::try_from(runs.len()) else { run_pool_overflow() };
    if off.checked_add(len).is_none() {
        run_pool_overflow();
    }
    run_pool.extend_from_slice(runs);
    (off, len)
}

/// Compacts `run_pool` when dead runs push its length past `max(live_runs * 2, MIN_COMPACT_POOL)`.
pub(super) fn maybe_compact_run_pool(
    lines: &mut [AutoLine],
    run_pool: &mut Vec<AutoRun>,
    live_runs: usize,
) {
    if run_pool.len() > live_runs.saturating_mul(2).max(MIN_COMPACT_POOL) {
        compact_run_pool(lines, run_pool, live_runs, 0);
    }
}

fn compact_run_pool(
    lines: &mut [AutoLine],
    run_pool: &mut Vec<AutoRun>,
    live_runs: usize,
    extra: usize,
) {
    let mut next = Vec::with_capacity(live_runs.saturating_add(extra));
    for line in lines {
        let len = line.run_len as usize;
        if len == 0 {
            line.run_off = 0;
            continue;
        }
        let old_off = line.run_off as usize;
        let Ok(new_off) = u32::try_from(next.len()) else { run_pool_overflow() };
        next.extend_from_slice(&run_pool[old_off..old_off + len]);
        line.run_off = new_off;
    }
    debug_assert_eq!(next.len(), live_runs);
    *run_pool = next;
}

#[cold]
#[inline(never)]
fn run_pool_overflow() -> ! {
    panic!("AutoDoc run_pool exceeded u32::MAX live runs");
}

/// Rebuilds the 64-line byte-length checkpoint vector, returning an empty `Vec` when `byte_len == 0`.
pub(super) fn rebuild_block_bytes(lines: &[AutoLine], byte_len: usize) -> Vec<usize> {
    if byte_len == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(lines.len().div_ceil(BLOCK_LINES));
    for chunk in lines.chunks(BLOCK_LINES) {
        out.push(chunk.iter().fold(0usize, |acc, line| acc.saturating_add(line.total_bytes())));
    }
    out
}

/// Applies a single line's text-length delta to `block_bytes[block]`, allocating block `0` when
/// transitioning out of an empty document (`block_bytes.is_empty()`).
pub(super) fn update_block_len(
    block_bytes: &mut Vec<usize>,
    block: usize,
    old_len: usize,
    new_len: usize,
) {
    if let Some(slot) = block_bytes.get_mut(block) {
        *slot = (*slot - old_len) + new_len;
    } else {
        debug_assert_eq!(block, 0);
        debug_assert_eq!(old_len, 0);
        block_bytes.push(new_len);
    }
}

/// Returns the starting document byte offset of `line`, summing 64-line checkpoints first.
pub(super) fn line_byte_offset(
    lines: &[AutoLine],
    block_bytes: &[usize],
    byte_len: usize,
    line: usize,
) -> Option<usize> {
    if line >= lines.len() {
        return None;
    }
    if byte_len == 0 {
        return Some(0);
    }
    let block = line / BLOCK_LINES;
    let base = block_bytes[..block].iter().copied().fold(0usize, usize::saturating_add);
    let offset = lines[block * BLOCK_LINES..line]
        .iter()
        .fold(base, |acc, entry| acc.saturating_add(entry.total_bytes()));
    Some(offset)
}

/// Resolves `(start, end)` document byte offsets using 64-line checkpoints, resuming from
/// `start`'s block when `end > start` and resolving independently when `end < start`.
pub(super) fn locate_byte_pair(
    lines: &[AutoLine],
    base_text: &str,
    block_bytes: &[usize],
    byte_len: usize,
    start: usize,
    end: usize,
) -> Result<(ByteLoc, ByteLoc), EditError> {
    let (start_loc, block, block_off) =
        locate_byte_from(lines, base_text, block_bytes, byte_len, start, 0, 0)?;
    if end == start {
        return Ok((start_loc, start_loc));
    }
    let (resume_block, resume_off) = if end > start { (block, block_off) } else { (0, 0) };
    let end_loc =
        locate_byte_from(lines, base_text, block_bytes, byte_len, end, resume_block, resume_off)?.0;
    Ok((start_loc, end_loc))
}

fn locate_byte_from(
    lines: &[AutoLine],
    base_text: &str,
    block_bytes: &[usize],
    byte_len: usize,
    target: usize,
    mut block: usize,
    mut offset: usize,
) -> Result<(ByteLoc, usize, usize), EditError> {
    if target > byte_len {
        return Err(EditError::ByteOutOfBounds { offset: target, len: byte_len });
    }
    // Keep the final block intact so `target == byte_len` on a line ending a full 64-line block
    // (where `ending == LineEnding::None`) still lands on that line.
    while block + 1 < block_bytes.len() && offset.saturating_add(block_bytes[block]) <= target {
        offset = offset.saturating_add(block_bytes[block]);
        block += 1;
    }
    let start_idx = block * BLOCK_LINES;
    let end_idx = start_idx.saturating_add(BLOCK_LINES).min(lines.len());
    let mut line_start = offset;
    for (rel, line) in lines[start_idx..end_idx].iter().enumerate() {
        let line_end = line_start + line.text_len();
        let next_start = line_end + line.ending.len_bytes();
        if (target < next_start || target == line_end)
            && let Some(loc) = check_byte_in_line(
                start_idx + rel,
                line_start,
                line.as_str(base_text),
                line.ending,
                target,
            )?
        {
            return Ok((loc, block, offset));
        }
        line_start = next_start;
    }
    Err(EditError::ByteOutOfBounds { offset: target, len: byte_len })
}

#[cfg(debug_assertions)]
pub(super) fn debug_assert_store(
    lines: &[AutoLine],
    base_text: &str,
    base_ref_lines: usize,
    owned_text_bytes: usize,
    run_pool: &[AutoRun],
    live_runs: usize,
    block_bytes: &[usize],
    byte_len: usize,
) {
    let mut expected_base_refs = 0usize;
    let mut expected_owned = 0usize;
    let mut expected_runs = 0usize;
    let mut expected_bytes = 0usize;
    for line in lines {
        match &line.text {
            LineText::Base { off, len } => {
                expected_base_refs += 1;
                debug_assert!(*len > 0);
                debug_assert!((*off as usize) + (*len as usize) <= base_text.len());
            }
            LineText::Owned(s) => expected_owned += s.len(),
        }
        expected_runs += line.run_len as usize;
        expected_bytes += line.total_bytes();
        if line.run_len > 0 {
            debug_assert!((line.run_off as usize) + (line.run_len as usize) <= run_pool.len());
        }
    }
    debug_assert_eq!(base_ref_lines, expected_base_refs);
    debug_assert_eq!(base_ref_lines == 0, base_text.is_empty());
    debug_assert_eq!(owned_text_bytes, expected_owned);
    debug_assert_eq!(live_runs, expected_runs);
    debug_assert!(live_runs <= run_pool.len());
    debug_assert_eq!(byte_len, expected_bytes);
    debug_assert_eq!(block_bytes, rebuild_block_bytes(lines, byte_len).as_slice());
}
