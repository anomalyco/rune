//! Full UAX #9 bidirectional resolver (`P2–P3`, `X1–X10`, `W1–W7`, `N0`, `N1–N2`, `I1–I2`,
//! `L1` including paragraph-end trailing whitespace/isolates/PDI, and `L2` visual run reorder)
//! with explicit `byte_order_ltr: bool` (zero thread-locals).

#![forbid(unsafe_code)]

use rune_unicode::{BidiClass, BidiMirroringGlyph, BidiPairedBracketType};

use super::{BaseDirection, BidiLevel};

/// Returns whether a character with `bidi_class` requires full UAX #9 resolution.
#[inline]
pub const fn needs_bidi_resolution(bidi_class: BidiClass) -> bool {
    (class_mask(bidi_class) & BIDI_MASK) != 0
}

/// UAX #9 L2 visual run reorder in-place.
pub fn reorder_visual<T>(items: &mut [T], level_of: impl Fn(&T) -> BidiLevel) {
    let count = items.len();
    if count <= 1 { return; }
    let (mut max_level, mut min_odd) = (0_u8, u8::MAX);
    for item in items.iter() {
        let lvl = level_of(item).to_u8();
        max_level = max_level.max(lvl);
        if (lvl & 1) != 0 && lvl < min_odd { min_odd = lvl; }
    }
    if min_odd > max_level { return; }
    for lvl in (min_odd..=max_level).rev() {
        let mut i = 0;
        while i < count {
            if level_of(&items[i]).to_u8() >= lvl {
                let mut end = i + 1;
                while end < count && level_of(&items[end]).to_u8() >= lvl { end += 1; }
                items[i..end].reverse();
                i = end;
            }
            i += 1;
        }
    }
}

/// Maximum element capacity retained per reusable scratch buffer after resolving or clearing,
/// matching `Analyzer`'s `MAX_RETAINED_SCRATCH_ELEMS` to bound post-spike heap retention while
/// keeping steady-state calls allocation-free.
const MAX_RETAINED_BIDI_SCRATCH: usize = 4_096;

#[inline]
fn clear_and_shrink<T>(v: &mut Vec<T>) {
    v.clear();
    if v.capacity() > MAX_RETAINED_BIDI_SCRATCH {
        v.shrink_to(MAX_RETAINED_BIDI_SCRATCH);
    }
}

/// Reusable UAX #9 bidirectional resolver (per-paragraph P1–P3 + X1–I2 + L1).
#[derive(Clone, Default)]
pub struct BidiResolver {
    base_level: BidiLevel,
    pub levels: Vec<BidiLevel>,
    /// Per-paragraph `(char_start, base_level)` entries in ascending `char_start` order.
    pub para_base_levels: Vec<(u32, BidiLevel)>,
    all_chars: Vec<(char, BidiClass, BidiMirroringGlyph)>,
    initial_types: Vec<BidiClass>,
    types: Vec<BidiClass>,
    fsi_rtl: Vec<u8>,
    fsi_stack: Vec<u8>,
    #[cfg(test)]
    fsi_steps: usize,
    brackets: Vec<(usize, char, BidiMirroringGlyph)>,
    bracket_pairs: Vec<(usize, usize)>,
    runs: Vec<IsolatingRun>,
    indices: Vec<usize>,
    para_levels_scratch: Vec<BidiLevel>,
}

impl BidiResolver {
    #[inline]
    pub fn base_level(&self) -> BidiLevel { self.base_level }

    #[cfg(test)]
    #[inline]
    fn fsi_steps(&self) -> usize { self.fsi_steps }

    fn clear_scratch(&mut self) {
        clear_and_shrink(&mut self.all_chars);
        clear_and_shrink(&mut self.initial_types);
        clear_and_shrink(&mut self.types);
        clear_and_shrink(&mut self.fsi_rtl);
        clear_and_shrink(&mut self.fsi_stack);
        clear_and_shrink(&mut self.brackets);
        clear_and_shrink(&mut self.bracket_pairs);
        clear_and_shrink(&mut self.runs);
        clear_and_shrink(&mut self.indices);
        clear_and_shrink(&mut self.para_levels_scratch);
    }

    pub fn clear(&mut self) {
        self.clear_scratch();
        clear_and_shrink(&mut self.para_base_levels);
        clear_and_shrink(&mut self.levels);
        #[cfg(test)]
        {
            self.fsi_steps = 0;
        }
        self.base_level = BidiLevel::new(0);
    }

    /// Resolves UAX #9 embedding levels independently per paragraph separated by `B`
    /// (`ParagraphSeparator`). When `byte_order_ltr` is `true`, bypasses UAX #9 completely.
    #[inline]
    pub fn resolve(
        &mut self,
        chars: impl Iterator<Item = (char, BidiClass, BidiMirroringGlyph)>,
        base_direction: BaseDirection,
        byte_order_ltr: bool,
    ) {
        self.clear();
        if byte_order_ltr { return; }
        self.all_chars.extend(chars);
        self.finish_resolve(base_direction);
    }

    #[inline(never)]
    fn finish_resolve(&mut self, base_direction: BaseDirection) {
        let total = self.all_chars.len();
        if total == 0 {
            self.base_level = match base_direction {
                BaseDirection::Rtl => BidiLevel::new(1),
                BaseDirection::Auto | BaseDirection::Ltr => BidiLevel::new(0),
            };
            return;
        }
        self.levels.reserve(total);

        let allow_ltr_fast = base_direction != BaseDirection::Rtl;
        let mut p_start = 0_usize;
        while p_start < total {
            let mut p_end = p_start;
            let mut para_needs_bidi = false;
            while p_end < total {
                let (ch, ty, _) = self.all_chars[p_end];
                p_end += 1;
                para_needs_bidi |= needs_bidi_resolution(ty);
                if ty == BidiClass::ParagraphSeparator {
                    if ch == '\r' && p_end < total && self.all_chars[p_end].0 == '\n' {
                        para_needs_bidi |= needs_bidi_resolution(self.all_chars[p_end].1);
                        p_end += 1;
                    }
                    break;
                }
            }
            let p_lvl = if allow_ltr_fast && !para_needs_bidi {
                #[cfg(test)]
                {
                    self.fsi_steps = 0;
                }
                let lvl = BidiLevel::new(0);
                self.levels.resize(self.levels.len() + (p_end - p_start), lvl);
                lvl
            } else {
                let lvl = self.resolve_paragraph(p_start, p_end, base_direction);
                self.levels.extend_from_slice(&self.para_levels_scratch);
                lvl
            };
            if p_start == 0 {
                self.base_level = p_lvl;
            }
            self.para_base_levels.push((p_start as u32, p_lvl));
            p_start = p_end;
        }
        if self.para_base_levels.iter().all(|&(_, l)| l == self.base_level) {
            clear_and_shrink(&mut self.para_base_levels);
        }
        self.clear_scratch();
    }

    fn resolve_paragraph(&mut self, p_start: usize, p_end: usize, base_direction: BaseDirection) -> BidiLevel {
        self.initial_types.clear();
        self.types.clear();
        self.fsi_rtl.clear();
        self.fsi_stack.clear();
        #[cfg(test)]
        {
            self.fsi_steps = 0;
        }
        self.brackets.clear();
        self.bracket_pairs.clear();
        self.runs.clear();
        self.indices.clear();
        self.para_levels_scratch.clear();

        let len = p_end - p_start;
        let mut needs_bidi = false;
        let mut has_fsi = false;
        for local_i in 0..len {
            let (ch, ty, bracket) = self.all_chars[p_start + local_i];
            self.initial_types.push(ty);
            if bracket.paired_bracket_type != BidiPairedBracketType::None {
                self.brackets.push((local_i, ch, bracket));
            }
            needs_bidi |= (class_mask(ty) & BIDI_MASK) != 0;
            has_fsi |= ty == BidiClass::FirstStrongIsolate;
        }
        let para_base = match base_direction {
            BaseDirection::Auto => default_level(&self.initial_types),
            BaseDirection::Ltr => BidiLevel::new(0),
            BaseDirection::Rtl => BidiLevel::new(1),
        };
        if !needs_bidi && para_base.to_u8() == 0 {
            self.para_levels_scratch.resize(len, para_base);
            return para_base;
        }
        if has_fsi {
            self.precompute_fsi_directions(len);
        }
        let saved_base = self.base_level;
        self.base_level = para_base;
        self.types.extend_from_slice(&self.initial_types);
        self.resolve_explicit_levels();
        self.resolve_isolating_runs();
        for i in 0..self.runs.len() {
            if self.runs[i].in_sequence { continue; }
            self.types.truncate(len);
            self.indices.clear();
            let (mut cur, level, sos) = (i, self.runs[i].level, self.runs[i].sos);
            let mut eos;
            loop {
                let run = &self.runs[cur];
                for j in run.start..run.end {
                    let ty = self.types[j];
                    if !is_removed_by_x9(ty) {
                        self.types.push(ty);
                        self.indices.push(j);
                    }
                }
                eos = run.eos;
                match run.next { Some(n) => cur = n, None => break }
            }
            self.resolve_sequence(level.to_u8(), sos, eos, self.indices.len());
        }
        self.apply_l1(len);
        self.base_level = saved_base;
        para_base
    }

    /// UAX #9 X5c / P2–P3: precomputes the resolved direction (`1` = RTL, `0` = LTR) for every
    /// `FirstStrongIsolate` in `self.initial_types[..len]` in one `O(N)` reverse pass.
    fn precompute_fsi_directions(&mut self, len: usize) {
        self.fsi_rtl.clear();
        self.fsi_rtl.resize(len, 0);
        self.fsi_stack.clear();
        #[cfg(test)]
        {
            self.fsi_steps = 0;
        }
        let mut cur_rtl = 0_u8;
        for i in (0..len).rev() {
            #[cfg(test)]
            {
                self.fsi_steps += 1;
            }
            match self.initial_types[i] {
                BidiClass::PopDirectionalIsolate => {
                    self.fsi_stack.push(cur_rtl);
                    cur_rtl = 0;
                }
                BidiClass::FirstStrongIsolate => {
                    self.fsi_rtl[i] = cur_rtl;
                    cur_rtl = self.fsi_stack.pop().unwrap_or(0);
                }
                BidiClass::LeftToRightIsolate | BidiClass::RightToLeftIsolate => {
                    cur_rtl = self.fsi_stack.pop().unwrap_or(0);
                }
                BidiClass::LeftToRight => cur_rtl = 0,
                BidiClass::RightToLeft | BidiClass::ArabicLetter => cur_rtl = 1,
                _ => {}
            }
        }
    }

    fn resolve_explicit_levels(&mut self) {
        let (base, len) = (self.base_level, self.types.len());
        self.para_levels_scratch.clear();
        self.para_levels_scratch.resize(len, BidiLevel::new(0));
        let mut stack = ExplicitStack::new();
        let (mut overflow_iso, mut overflow_emb, mut valid_iso) = (0_u32, 0_u32, 0_u32);
        stack.push(base, BidiClass::OtherNeutral, false);

        for i in 0..len {
            let t = self.types[i];
            let m = class_mask(t);
            if (m & EXPLICIT_MASK) != 0 {
                let is_iso = (m & ISOLATE_MASK) != 0;
                let is_rtl = if t == BidiClass::FirstStrongIsolate {
                    self.fsi_rtl.get(i).copied() == Some(1)
                } else {
                    (m & RTL_MASK) != 0
                };
                if is_iso {
                    self.para_levels_scratch[i] = stack.level();
                    if stack.override_status() != BidiClass::OtherNeutral {
                        self.types[i] = stack.override_status();
                    }
                }
                let next_lvl = if is_rtl { next_odd(stack.level()) } else { next_even(stack.level()) };
                if next_lvl <= BidiLevel::MAX && overflow_iso == 0 && overflow_emb == 0 {
                    if is_iso { valid_iso += 1; }
                    let ov = match t {
                        BidiClass::LeftToRightOverride => BidiClass::LeftToRight,
                        BidiClass::RightToLeftOverride => BidiClass::RightToLeft,
                        _ => BidiClass::OtherNeutral,
                    };
                    stack.push(next_lvl, ov, is_iso);
                } else if is_iso {
                    overflow_iso += 1;
                } else if overflow_iso == 0 {
                    overflow_emb += 1;
                }
            } else if t == BidiClass::PopDirectionalIsolate {
                if overflow_iso > 0 {
                    overflow_iso -= 1;
                } else if valid_iso > 0 {
                    overflow_emb = 0;
                    while !stack.is_isolate() { stack.pop(); }
                    stack.pop();
                    valid_iso -= 1;
                }
                self.para_levels_scratch[i] = stack.level();
                if stack.override_status() != BidiClass::OtherNeutral {
                    self.types[i] = stack.override_status();
                }
            } else if t == BidiClass::PopDirectionalFormat {
                self.para_levels_scratch[i] = stack.level();
                if overflow_iso == 0 {
                    if overflow_emb > 0 { overflow_emb -= 1; }
                    else if !stack.is_isolate() && stack.depth >= 2 { stack.pop(); }
                }
            } else if t == BidiClass::ParagraphSeparator {
                stack.depth = 1;
                overflow_iso = 0;
                overflow_emb = 0;
                valid_iso = 0;
                self.para_levels_scratch[i] = base;
            } else if t != BidiClass::BoundaryNeutral {
                self.para_levels_scratch[i] = stack.level();
                if stack.override_status() != BidiClass::OtherNeutral {
                    self.types[i] = stack.override_status();
                }
            }
        }
    }

    fn resolve_isolating_runs(&mut self) {
        let len = self.types.len();
        self.runs.clear();
        let Some(start) = (0..len).find(|&i| !is_removed_by_x9(self.types[i])) else { return };
        let (mut level, mut offset) = (self.para_levels_scratch[start], 0);
        for i in (start + 1)..len {
            if is_removed_by_x9(self.types[i]) { continue; }
            if self.para_levels_scratch[i] != level {
                self.runs.push(IsolatingRun::new(level, offset, i));
                offset = i;
                level = self.para_levels_scratch[i];
            }
        }
        if offset < len { self.runs.push(IsolatingRun::new(level, offset, len)); }
        for run in &mut self.runs {
            while run.start < run.end && is_removed_by_x9(self.types[run.start]) { run.start += 1; }
            while run.end > run.start && is_removed_by_x9(self.types[run.end - 1]) { run.end -= 1; }
            if run.start == run.end { continue; }
            run.starts_with_pdi = self.initial_types[run.start] == BidiClass::PopDirectionalIsolate;
            let prev_lvl = (0..run.start).rev()
                .find(|&i| !is_removed_by_x9(self.types[i]))
                .map_or(self.base_level, |i| self.para_levels_scratch[i]);
            run.sos = type_from_level(prev_lvl.max(run.level));
            if is_isolate_initiator(self.initial_types[run.end - 1]) {
                run.ends_with_isolate = true;
                run.eos = type_from_level(self.base_level.max(run.level));
            } else {
                let next_lvl = (run.end..len)
                    .find(|&i| !is_removed_by_x9(self.types[i]))
                    .map_or(self.base_level, |i| self.para_levels_scratch[i]);
                run.eos = type_from_level(next_lvl.max(run.level));
            }
        }
        for i in 0..self.runs.len() {
            if self.runs[i].ends_with_isolate {
                let lvl = self.runs[i].level;
                if let Some(j) = ((i + 1)..self.runs.len())
                    .find(|&j| self.runs[j].starts_with_pdi && self.runs[j].level == lvl)
                {
                    self.runs[i].next = Some(j);
                    self.runs[j].in_sequence = true;
                }
            }
        }
    }

    fn resolve_sequence(&mut self, level: u8, sos: BidiClass, eos: BidiClass, len: usize) {
        if len == 0 { return; }
        let base = self.initial_types.len();
        resolve_weak(&mut self.types[base..], sos, eos, len);
        self.resolve_brackets(level, sos, len);
        let types = &mut self.types[base..];
        resolve_neutrals(types, level, sos, eos, len);
        for (i, &t) in types[..len].iter().enumerate() {
            let idx = self.indices[i];
            self.para_levels_scratch[idx] = if (level & 1) == 0 {
                let inc = if t == BidiClass::RightToLeft { 1 } else if t != BidiClass::LeftToRight { 2 } else { 0 };
                BidiLevel::new(level + inc)
            } else {
                BidiLevel::new(level + u8::from(t != BidiClass::RightToLeft))
            };
        }
    }

    fn resolve_brackets(&mut self, level: u8, sos: BidiClass, len: usize) {
        if self.brackets.is_empty() { return; }
        let types = &mut self.types[self.initial_types.len()..];
        let base_pairs = self.bracket_pairs.len();
        let mut stack = BracketStack::new();
        for (i, &ty) in types[..len].iter().enumerate() {
            if ty != BidiClass::OtherNeutral { continue; }
            if let Ok(bi) = self.brackets.binary_search_by_key(&self.indices[i], |x| x.0) {
                let (_, ch, bracket) = self.brackets[bi];
                match bracket.paired_bracket_type {
                    BidiPairedBracketType::Open => {
                        if stack.depth == MAX_BRACKET_STACK { break; }
                        if let Some(mirror) = bracket.mirroring_glyph { stack.push(i, mirror); }
                    }
                    BidiPairedBracketType::Close => {
                        if let Some(open) = stack.find_and_pop(ch) { self.bracket_pairs.push((open, i)); }
                    }
                    _ => {}
                }
            }
        }
        if self.bracket_pairs.len() == base_pairs { return; }
        let embed_dir = if (level & 1) != 0 { BidiClass::RightToLeft } else { BidiClass::LeftToRight };
        let pairs = &mut self.bracket_pairs[base_pairs..];
        rune_core::sort::small_sort_unstable_by(pairs, |a, b| a.0 < b.0);
        for pair in pairs {
            let mut pair_dir = BidiClass::OtherNeutral;
            for &ty in &types[(pair.0 + 1)..pair.1] {
                let dir = strong_for_n0(ty);
                if dir != BidiClass::OtherNeutral {
                    pair_dir = dir;
                    if dir == embed_dir { break; }
                }
            }
            if pair_dir == BidiClass::OtherNeutral {
                pair.0 = self.indices[pair.0];
                pair.1 = self.indices[pair.1];
                continue;
            }
            if pair_dir != embed_dir {
                pair_dir = types[..pair.0].iter().rev()
                    .map(|&ty| strong_for_n0(ty))
                    .find(|&d| d != BidiClass::OtherNeutral)
                    .unwrap_or(sos);
                if pair_dir == embed_dir || pair_dir == BidiClass::OtherNeutral { pair_dir = embed_dir; }
            }
            types[pair.0] = pair_dir;
            types[pair.1] = pair_dir;
            for &(start, end) in &[(pair.0 + 1, pair.1), (pair.1 + 1, len)] {
                for i in start..end {
                    if self.initial_types[self.indices[i]] == BidiClass::NonspacingMark {
                        types[i] = pair_dir;
                    } else {
                        break;
                    }
                }
            }
            pair.0 = self.indices[pair.0];
            pair.1 = self.indices[pair.1];
        }
    }

    fn apply_l1(&mut self, len: usize) {
        // UAX #9 L1 rules 1–3: reset segment/paragraph separators and immediately preceding
        // whitespace, isolate initiators, and PDIs (skipping X9-removed formatting/BN).
        for i in 0..len {
            let t = self.initial_types[i];
            if t == BidiClass::SegmentSeparator || t == BidiClass::ParagraphSeparator {
                self.para_levels_scratch[i] = self.base_level;
                for j in (0..i).rev() {
                    let jt = self.initial_types[j];
                    if is_removed_by_x9(jt) { continue; }
                    if is_l1_resettable(jt) { self.para_levels_scratch[j] = self.base_level; } else { break; }
                }
            }
        }
        // UAX #9 L1 rule 4: trailing whitespace, isolate initiators, and PDIs at paragraph end
        // reset to the paragraph's base embedding level.
        for i in (0..len).rev() {
            let t = self.initial_types[i];
            if is_removed_by_x9(t) { continue; }
            if is_l1_resettable(t) { self.para_levels_scratch[i] = self.base_level; } else { break; }
        }
        // UAX #9 X9 / L1: inherit X9-removed formatting and BN levels in a separate forward pass
        // after all separator and paragraph-end resets have settled.
        for i in 0..len {
            if is_removed_by_x9(self.initial_types[i]) {
                self.para_levels_scratch[i] = if i == 0 { self.base_level } else { self.para_levels_scratch[i - 1] };
            }
        }
    }
}

fn resolve_weak(types: &mut [BidiClass], sos: BidiClass, eos: BidiClass, len: usize) {
    const W1_MASK: u32 = ISOLATE_MASK | class_mask(BidiClass::PopDirectionalIsolate);
    const W2_MASK: u32 = class_mask(BidiClass::LeftToRight) | class_mask(BidiClass::RightToLeft) | class_mask(BidiClass::ArabicLetter);
    const W4_MASK: u32 = class_mask(BidiClass::EuropeanSeparator) | class_mask(BidiClass::CommonSeparator);
    const W6_MASK: u32 = class_mask(BidiClass::EuropeanSeparator) | class_mask(BidiClass::EuropeanTerminator) | class_mask(BidiClass::CommonSeparator);

    let (mut prev, mut prev_strong) = (sos, sos);
    for i in 0..len {
        let mut t = types[i];
        let m = class_mask(t);
        if t == BidiClass::NonspacingMark { types[i] = prev; continue; }
        if (m & W1_MASK) != 0 { prev = BidiClass::OtherNeutral; continue; }
        if t == BidiClass::EuropeanNumber && prev_strong == BidiClass::ArabicLetter {
            t = BidiClass::ArabicNumber;
            types[i] = t;
        } else if (m & W2_MASK) != 0 {
            prev_strong = t;
            if t == BidiClass::ArabicLetter { t = BidiClass::RightToLeft; types[i] = t; }
        } else if (m & W4_MASK) != 0 && i + 1 < len {
            let mut next = types[i + 1];
            if next == BidiClass::EuropeanNumber && prev_strong == BidiClass::ArabicLetter { next = BidiClass::ArabicNumber; }
            if prev == BidiClass::EuropeanNumber && next == BidiClass::EuropeanNumber {
                t = BidiClass::EuropeanNumber; types[i] = t;
            } else if t == BidiClass::CommonSeparator && prev == BidiClass::ArabicNumber && next == BidiClass::ArabicNumber {
                t = BidiClass::ArabicNumber; types[i] = t;
            }
        }
        prev = t;
    }

    let mut i = 0;
    while i < len {
        if types[i] == BidiClass::EuropeanTerminator {
            let mut limit = i + 1;
            while limit < len && types[limit] == BidiClass::EuropeanTerminator { limit += 1; }
            let mut adj = if i == 0 { sos } else { types[i - 1] };
            if adj != BidiClass::EuropeanNumber { adj = if limit == len { eos } else { types[limit] }; }
            if adj == BidiClass::EuropeanNumber { types[i..limit].fill(BidiClass::EuropeanNumber); }
            i = limit;
        }
        i += 1;
    }

    prev_strong = sos;
    for t in &mut types[..len] {
        let cur = *t;
        if (class_mask(cur) & W6_MASK) != 0 { *t = BidiClass::OtherNeutral; }
        else if cur == BidiClass::EuropeanNumber && prev_strong == BidiClass::LeftToRight { *t = BidiClass::LeftToRight; }
        else if cur == BidiClass::LeftToRight || cur == BidiClass::RightToLeft { prev_strong = cur; }
    }
}

fn resolve_neutrals(types: &mut [BidiClass], level: u8, sos: BidiClass, eos: BidiClass, len: usize) {
    const N_MASK: u32 = class_mask(BidiClass::ParagraphSeparator) | class_mask(BidiClass::SegmentSeparator)
        | class_mask(BidiClass::WhiteSpace) | class_mask(BidiClass::OtherNeutral)
        | ISOLATE_MASK | class_mask(BidiClass::PopDirectionalIsolate);

    let mut i = 0;
    while i < len {
        if (class_mask(types[i]) & N_MASK) != 0 {
            let mut limit = i + 1;
            while limit < len && (class_mask(types[limit]) & N_MASK) != 0 { limit += 1; }
            let mut leading = if i == 0 { sos } else { types[i - 1] };
            if matches!(leading, BidiClass::ArabicNumber | BidiClass::EuropeanNumber) { leading = BidiClass::RightToLeft; }
            let mut trailing = if limit == len { eos } else { types[limit] };
            if matches!(trailing, BidiClass::ArabicNumber | BidiClass::EuropeanNumber) { trailing = BidiClass::RightToLeft; }
            let resolved = if leading == trailing { leading }
                else if (level & 1) != 0 { BidiClass::RightToLeft } else { BidiClass::LeftToRight };
            types[i..limit].fill(resolved);
            i = limit;
        } else {
            i += 1;
        }
    }
}

fn default_level(types: &[BidiClass]) -> BidiLevel {
    let mut iso = 0_u32;
    for &ty in types {
        match ty {
            BidiClass::RightToLeftIsolate | BidiClass::LeftToRightIsolate | BidiClass::FirstStrongIsolate => iso += 1,
            BidiClass::PopDirectionalIsolate if iso > 0 => iso -= 1,
            BidiClass::LeftToRight if iso == 0 => return BidiLevel::new(0),
            BidiClass::RightToLeft | BidiClass::ArabicLetter if iso == 0 => return BidiLevel::new(1),
            _ => {}
        }
    }
    BidiLevel::new(0)
}

#[inline] const fn next_even(l: BidiLevel) -> BidiLevel { BidiLevel::new((l.to_u8() + 2) & !1) }
#[inline] const fn next_odd(l: BidiLevel) -> BidiLevel { BidiLevel::new((l.to_u8() + 1) | 1) }
#[inline] const fn type_from_level(l: BidiLevel) -> BidiClass { if l.is_rtl() { BidiClass::RightToLeft } else { BidiClass::LeftToRight } }
#[inline] const fn strong_for_n0(ty: BidiClass) -> BidiClass {
    match ty {
        BidiClass::EuropeanNumber | BidiClass::ArabicNumber | BidiClass::ArabicLetter | BidiClass::RightToLeft => BidiClass::RightToLeft,
        BidiClass::LeftToRight => BidiClass::LeftToRight,
        _ => BidiClass::OtherNeutral,
    }
}
#[inline] const fn is_isolate_initiator(ty: BidiClass) -> bool { (class_mask(ty) & ISOLATE_MASK) != 0 }
#[inline] const fn is_removed_by_x9(ty: BidiClass) -> bool { (class_mask(ty) & REMOVED_BY_X9_MASK) != 0 }
#[inline] const fn is_l1_resettable(ty: BidiClass) -> bool {
    (class_mask(ty) & (ISOLATE_MASK | class_mask(BidiClass::WhiteSpace) | class_mask(BidiClass::PopDirectionalIsolate))) != 0
}

const ISOLATE_MASK: u32 = class_mask(BidiClass::LeftToRightIsolate) | class_mask(BidiClass::RightToLeftIsolate) | class_mask(BidiClass::FirstStrongIsolate);
const EXPLICIT_MASK: u32 = ISOLATE_MASK | class_mask(BidiClass::LeftToRightEmbedding) | class_mask(BidiClass::RightToLeftEmbedding) | class_mask(BidiClass::LeftToRightOverride) | class_mask(BidiClass::RightToLeftOverride);
const RTL_MASK: u32 = class_mask(BidiClass::RightToLeftEmbedding) | class_mask(BidiClass::RightToLeftOverride) | class_mask(BidiClass::RightToLeftIsolate);
const REMOVED_BY_X9_MASK: u32 = class_mask(BidiClass::LeftToRightEmbedding) | class_mask(BidiClass::RightToLeftEmbedding) | class_mask(BidiClass::LeftToRightOverride) | class_mask(BidiClass::RightToLeftOverride) | class_mask(BidiClass::PopDirectionalFormat) | class_mask(BidiClass::BoundaryNeutral);
const BIDI_MASK: u32 = EXPLICIT_MASK | class_mask(BidiClass::RightToLeft) | class_mask(BidiClass::ArabicLetter) | class_mask(BidiClass::ArabicNumber);

const fn class_mask(t: BidiClass) -> u32 {
    let bit = match t {
        BidiClass::LeftToRight => 0, BidiClass::RightToLeft => 1, BidiClass::EuropeanNumber => 2,
        BidiClass::EuropeanSeparator => 3, BidiClass::EuropeanTerminator => 4, BidiClass::ArabicNumber => 5,
        BidiClass::CommonSeparator => 6, BidiClass::ParagraphSeparator => 7, BidiClass::SegmentSeparator => 8,
        BidiClass::WhiteSpace => 9, BidiClass::OtherNeutral => 10, BidiClass::LeftToRightEmbedding => 11,
        BidiClass::LeftToRightOverride => 12, BidiClass::ArabicLetter => 13, BidiClass::RightToLeftEmbedding => 14,
        BidiClass::RightToLeftOverride => 15, BidiClass::PopDirectionalFormat => 16, BidiClass::NonspacingMark => 17,
        BidiClass::BoundaryNeutral => 18, BidiClass::FirstStrongIsolate => 19, BidiClass::LeftToRightIsolate => 20,
        BidiClass::RightToLeftIsolate => 21, BidiClass::PopDirectionalIsolate => 22,
    };
    1 << bit
}

#[derive(Clone)]
struct IsolatingRun {
    level: BidiLevel, ends_with_isolate: bool, starts_with_pdi: bool,
    sos: BidiClass, eos: BidiClass, start: usize, end: usize,
    in_sequence: bool, next: Option<usize>,
}
impl IsolatingRun {
    fn new(level: BidiLevel, start: usize, end: usize) -> Self {
        Self { level, ends_with_isolate: false, starts_with_pdi: false, sos: BidiClass::OtherNeutral, eos: BidiClass::OtherNeutral, start, end, in_sequence: false, next: None }
    }
}

const MAX_STACK: usize = BidiLevel::MAX.to_u8() as usize;
struct ExplicitStack { levels: [BidiLevel; MAX_STACK + 1], overrides: [BidiClass; MAX_STACK + 1], isolates: [bool; MAX_STACK + 1], depth: usize }
impl ExplicitStack {
    fn new() -> Self { Self { levels: [BidiLevel::new(0); MAX_STACK + 1], overrides: [BidiClass::OtherNeutral; MAX_STACK + 1], isolates: [false; MAX_STACK + 1], depth: 0 } }
    fn push(&mut self, level: BidiLevel, ov: BidiClass, iso: bool) { let d = self.depth; self.levels[d] = level; self.overrides[d] = ov; self.isolates[d] = iso; self.depth += 1; }
    fn pop(&mut self) { if self.depth > 1 { self.depth -= 1; } }
    #[inline] fn level(&self) -> BidiLevel { self.levels[self.depth - 1] }
    #[inline] fn override_status(&self) -> BidiClass { self.overrides[self.depth - 1] }
    #[inline] fn is_isolate(&self) -> bool { self.isolates[self.depth - 1] }
}

const MAX_BRACKET_STACK: usize = 63;
struct BracketStack { openers: [(usize, char); MAX_BRACKET_STACK], depth: usize }
impl BracketStack {
    fn new() -> Self { Self { openers: [(0, '\0'); MAX_BRACKET_STACK], depth: 0 } }
    fn push(&mut self, offset: usize, closer: char) { self.openers[self.depth] = (offset, closer); self.depth += 1; }
    fn find_and_pop(&mut self, closer: char) -> Option<usize> {
        for i in (0..self.depth).rev() {
            let c = self.openers[i].1;
            if c == closer || (c == '\u{232A}' && closer == '\u{3009}') || (c == '\u{3009}' && closer == '\u{232A}') {
                self.depth = i;
                return Some(self.openers[i].0);
            }
        }
        None
    }
}

#[cfg(test)]
#[path = "bidi_tests.rs"]
mod tests;
