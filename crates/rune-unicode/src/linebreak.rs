//! Zero-allocation UAX #14 (Unicode 18.0.0) + CSS Text 3 rule-based line breaking.

use crate::grapheme::{GraphemeBoundaries, grapheme_boundaries};
use crate::tables::lb::LB_PAIR_TABLE;
use crate::{GeneralCategory as Gc, LineBreakClass as Lb, Script, lookup};

/// CSS Text 3 `line-break` strictness level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineBreakStrictness {
    Loose,
    Normal,
    #[default]
    Strict,
    Anywhere,
}

/// CSS Text 3 `word-break` mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineBreakWordOption {
    #[default]
    Normal,
    BreakAll,
    KeepAll,
    /// Keeps Hangul words (and particles immediately following closing brackets, closing
    /// quotation marks, or Han/Hanja ideographs) together per the UAX #14 LB27 note without
    /// changing Chinese or Japanese line breaks.
    KeepHangul,
}

/// Configuration for [`line_break_boundaries`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LineBreakOptions {
    pub strictness: LineBreakStrictness,
    pub word_option: LineBreakWordOption,
    pub ja_zh: bool,
}

#[derive(Clone, Copy, Debug)]
struct Tok {
    ch: char,
    lb: Lb,
    is_ea: bool,
    is_pi: bool,
    is_pf: bool,
    is_pe: bool,
    is_han: bool,
    is_hangul: bool,
    is_dotted: bool,
    is_ext_pict_cn: bool,
    is_keep_all: bool,
    is_zwj: bool,
}

#[inline]
fn resolve_tok(ch: char, opts: LineBreakOptions) -> Tok {
    let p = lookup(ch);
    let raw = p.line_break_class();
    let gc = p.general_category();
    let is_keep_all = matches!(
        raw,
        Lb::AI | Lb::AL | Lb::ID | Lb::NU | Lb::HY | Lb::H2 | Lb::H3 | Lb::JL | Lb::JV | Lb::JT
            | Lb::CJ | Lb::XX | Lb::SG | Lb::SA
    ) && !(raw == Lb::SA && matches!(gc, Gc::NonspacingMark | Gc::SpacingMark));

    let mut lb = match raw {
        Lb::AI | Lb::SG | Lb::XX => Lb::AL,
        Lb::SA => {
            if matches!(gc, Gc::NonspacingMark | Gc::SpacingMark) {
                Lb::CM
            } else {
                Lb::AL
            }
        }
        Lb::CJ => {
            if opts.word_option == LineBreakWordOption::BreakAll
                || matches!(
                    opts.strictness,
                    LineBreakStrictness::Normal | LineBreakStrictness::Loose
                )
            {
                Lb::ID
            } else {
                Lb::NS
            }
        }
        other => other,
    };
    let is_hangul = matches!(raw, Lb::H2 | Lb::H3 | Lb::JL | Lb::JV | Lb::JT);
    if opts.word_option == LineBreakWordOption::BreakAll && matches!(lb, Lb::AL | Lb::NU) {
        lb = Lb::ID;
    } else if opts.word_option == LineBreakWordOption::KeepHangul && is_hangul {
        lb = Lb::AL;
    }
    Tok {
        ch,
        lb,
        is_ea: p.east_asian_width().is_east_asian(),
        is_pi: gc == Gc::InitialPunctuation,
        is_pf: gc == Gc::FinalPunctuation,
        is_pe: gc == Gc::ClosePunctuation,
        is_han: raw == Lb::ID && p.script() == Script::Han,
        is_hangul,
        is_dotted: ch == '\u{25CC}',
        is_ext_pict_cn: p.is_extended_pictographic() && gc == Gc::Unassigned,
        is_keep_all,
        is_zwj: raw == Lb::ZWJ,
    }
}

/// UAX #14 LB10: treat any remaining (orphan) `CM` or `ZWJ` as plain `AL` (not `$EastAsian`).
#[inline]
const fn apply_lb10(tok: &mut Tok, break_all: bool) {
    if matches!(tok.lb, Lb::CM | Lb::ZWJ) {
        tok.lb = if break_all { Lb::ID } else { Lb::AL };
        tok.is_ea = false;
    }
}

#[inline]
const fn is_lb9_barrier(lb: Lb) -> bool {
    matches!(lb, Lb::BK | Lb::CR | Lb::LF | Lb::NL | Lb::SP | Lb::ZW)
}

#[inline]
const fn is_aksara_base(t: Tok) -> bool {
    matches!(t.lb, Lb::AK | Lb::AS) || t.is_dotted
}

#[inline]
const fn pair_cell(left: Lb, right: Lb) -> u8 {
    ((LB_PAIR_TABLE[left as usize] >> ((right as usize) * 2)) & 0x3) as u8
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpRun {
    None,
    Zw,
    Op,
    QuPi,
    ClCp,
    B2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NuState {
    None,
    Tail,
    Close,
}

#[derive(Clone, Copy, Debug)]
struct RuleState {
    prev2: Option<Tok>,
    prev: Tok,
    after_zwj: bool,
    sp_run: SpRun,
    ri_odd: bool,
    nu: NuState,
    lb15a_qu: bool,
    word_init_hy: bool,
    hl_hy: bool,
    ak_vi: bool,
}

impl RuleState {
    #[inline]
    fn from_first(mut first: Tok, break_all: bool) -> Self {
        let after_zwj = first.is_zwj;
        apply_lb10(&mut first, break_all);
        let lb15a_qu = first.lb == Lb::QU && first.is_pi;
        let sp_run = match first.lb {
            Lb::ZW => SpRun::Zw,
            Lb::OP => SpRun::Op,
            Lb::CL | Lb::CP => SpRun::ClCp,
            Lb::B2 => SpRun::B2,
            Lb::QU if lb15a_qu => SpRun::QuPi,
            _ => SpRun::None,
        };
        Self {
            prev2: None,
            prev: first,
            after_zwj,
            sp_run,
            ri_odd: first.lb == Lb::RI,
            nu: if first.lb == Lb::NU {
                NuState::Tail
            } else {
                NuState::None
            },
            lb15a_qu,
            word_init_hy: matches!(first.lb, Lb::HY | Lb::HH),
            hl_hy: false,
            ak_vi: false,
        }
    }

    #[inline]
    fn advance_token(&mut self, next: Tok, raw_zwj: bool) {
        let prev = self.prev;
        let lb15a_qu = next.lb == Lb::QU
            && next.is_pi
            && matches!(
                prev.lb,
                Lb::BK | Lb::CR | Lb::LF | Lb::NL | Lb::OP | Lb::QU | Lb::GL | Lb::SP | Lb::ZW
            );
        let word_init_hy = matches!(next.lb, Lb::HY | Lb::HH)
            && matches!(
                prev.lb,
                Lb::BK | Lb::CR | Lb::LF | Lb::NL | Lb::SP | Lb::ZW | Lb::CB | Lb::GL
            );
        let hl_hy = matches!(next.lb, Lb::HY | Lb::HH) && prev.lb == Lb::HL;
        let ak_vi = next.lb == Lb::VI && is_aksara_base(prev);
        let nu = match (self.nu, next.lb) {
            (_, Lb::NU) => NuState::Tail,
            (NuState::Tail, Lb::SY | Lb::IS) => NuState::Tail,
            (NuState::Tail, Lb::CL | Lb::CP) => NuState::Close,
            _ => NuState::None,
        };
        let sp_run = match next.lb {
            Lb::SP => self.sp_run,
            Lb::ZW => SpRun::Zw,
            Lb::OP => SpRun::Op,
            Lb::CL | Lb::CP => SpRun::ClCp,
            Lb::B2 => SpRun::B2,
            Lb::QU if lb15a_qu => SpRun::QuPi,
            _ => SpRun::None,
        };
        self.ri_odd = next.lb == Lb::RI && !self.ri_odd;
        self.prev2 = Some(prev);
        self.prev = next;
        self.after_zwj = raw_zwj;
        self.sp_run = sp_run;
        self.nu = nu;
        self.lb15a_qu = lb15a_qu;
        self.word_init_hy = word_init_hy;
        self.hl_hy = hl_hy;
        self.ak_vi = ak_vi;
    }
}

/// Peeks the next post-LB9 non-absorbed token starting at `from` given `base_barrier`.
#[inline]
fn peek_after(text: &str, mut from: usize, base_lb: Lb, opts: LineBreakOptions) -> Option<(Tok, usize)> {
    let barrier = is_lb9_barrier(base_lb);
    while from < text.len() {
        let ch = text[from..].chars().next()?;
        let next_pos = from + ch.len_utf8();
        let mut t = resolve_tok(ch, opts);
        if !barrier && matches!(t.lb, Lb::CM | Lb::ZWJ) {
            from = next_pos;
            continue;
        }
        apply_lb10(&mut t, opts.word_option == LineBreakWordOption::BreakAll);
        return Some((t, next_pos));
    }
    None
}

#[inline]
const fn is_tailored_ns(ch: char, opts: LineBreakOptions) -> bool {
    match opts.strictness {
        LineBreakStrictness::Normal => opts.ja_zh && matches!(ch, '\u{301C}' | '\u{30A0}'),
        LineBreakStrictness::Loose => {
            matches!(
                ch,
                '\u{3005}' | '\u{303B}' | '\u{309D}' | '\u{309E}' | '\u{30FD}' | '\u{30FE}'
            ) || (opts.ja_zh
                && matches!(
                    ch,
                    '\u{301C}'
                        | '\u{30A0}'
                        | '\u{30FB}'
                        | '\u{FF1A}'
                        | '\u{FF1B}'
                        | '\u{FF65}'
                        | '\u{203C}'
                        | '\u{2047}'..='\u{2049}'
                ))
        }
        LineBreakStrictness::Strict | LineBreakStrictness::Anywhere => false,
    }
}

/// Returns `true` when CSS Text 3 `Normal` or `Loose` relaxes a UAX #14 prohibition for
/// `(st.prev, right)` and no higher-precedence non-relaxed `LB12..LB22` rule forbids breaking.
/// Returning `false` falls through to base UAX #14 so non-relaxed prohibitions and non-CJK
/// (`ja_zh == false`) breaks such as `LB18` and `LB31` are preserved.
#[inline]
fn allows_css_tailored_break(
    st: &RuleState,
    right: Tok,
    text: &str,
    after_right: usize,
    opts: LineBreakOptions,
) -> bool {
    let left = st.prev;
    let l = left.lb;
    let r = right.lb;
    let loose = opts.strictness == LineBreakStrictness::Loose;
    let relax_ns = r == Lb::NS && is_tailored_ns(right.ch, opts);
    let relax_hyphen = loose && l == Lb::ID && matches!(right.ch, '\u{2010}' | '\u{2013}');
    let relax_in = loose && l == Lb::IN && r == Lb::IN;
    let relax_ex = loose && opts.ja_zh && r == Lb::EX && matches!(right.ch, '\u{FF01}' | '\u{FF1F}');
    let relax_po = loose
        && opts.ja_zh
        && r == Lb::PO
        && (right.is_ea
            || matches!(
                right.ch,
                '\u{00B0}' | '\u{2030}' | '\u{2032}' | '\u{2033}' | '\u{2035}' | '\u{2103}'
                    | '\u{2109}'
            ));
    let relax_pr = loose
        && opts.ja_zh
        && l == Lb::PR
        && (left.is_ea || matches!(left.ch, '\u{00A4}' | '\u{00B1}' | '\u{20AC}' | '\u{2116}'));

    if !(relax_ns || relax_hyphen || relax_in || relax_ex || relax_po || relax_pr) {
        return false;
    }

    // LB12 (GL ×), LB12a ([^SP HY HH] × GL), LB13 (× [CL CP EX SY], except tailored EX).
    if l == Lb::GL
        || (r == Lb::GL && !matches!(l, Lb::SP | Lb::HY | Lb::HH))
        || matches!(r, Lb::CL | Lb::CP | Lb::SY)
        || (r == Lb::EX && !relax_ex)
    {
        return false;
    }
    // LB14 (OP SP* ×) and LB15a (QU_Pi SP* ×).
    if l == Lb::OP
        || st.lb15a_qu
        || (l == Lb::SP && matches!(st.sp_run, SpRun::Op | SpRun::QuPi))
    {
        return false;
    }
    // LB15b (× SP* QU_Pf before closing/break/space context).
    if r == Lb::QU && right.is_pf {
        let n1 = peek_after(text, after_right, r, opts).map(|(t, _)| t.lb);
        if is_lb15b_follow(n1) {
            return false;
        }
    }
    // LB15c / LB15d (× IS; defer SP ÷ IS NU to base UAX #14).
    if r == Lb::IS {
        return false;
    }
    // LB16 ((CL | CP) SP* × NS, except tailored NS) and LB17 (B2 SP* × B2).
    if (!relax_ns
        && r == Lb::NS
        && (matches!(l, Lb::CL | Lb::CP) || (l == Lb::SP && st.sp_run == SpRun::ClCp)))
        || (r == Lb::B2 && (l == Lb::B2 || (l == Lb::SP && st.sp_run == SpRun::B2)))
    {
        return false;
    }
    // LB18 (SP ÷).
    if l == Lb::SP {
        return true;
    }
    // LB19 & LB19a (QU).
    if (r == Lb::QU && !right.is_pi) || (l == Lb::QU && !left.is_pf) {
        return false;
    }
    if r == Lb::QU
        && (!left.is_ea
            || peek_after(text, after_right, r, opts).is_none_or(|(t, _)| !t.is_ea))
    {
        return false;
    }
    if l == Lb::QU && (!right.is_ea || st.prev2.is_none_or(|p| !p.is_ea)) {
        return false;
    }
    // LB20 (÷ CB, CB ÷).
    if l == Lb::CB || r == Lb::CB {
        return true;
    }
    // LB21 (× [BA HH HY NS], BB ×, except tailored hyphens/NS), LB21a (HL (HY|HH) × [^HL]),
    // LB22 (× IN, except tailored IN ÷ IN).
    if r == Lb::HY
        || (matches!(r, Lb::BA | Lb::HH) && !relax_hyphen)
        || (r == Lb::NS && !relax_ns)
        || l == Lb::BB
        || (st.hl_hy && r != Lb::HL)
        || (r == Lb::IN && !relax_in)
    {
        return false;
    }
    true
}

#[inline]
const fn is_lb15b_follow(t: Option<Lb>) -> bool {
    match t {
        None => true,
        Some(lb) => matches!(
            lb,
            Lb::SP | Lb::GL | Lb::WJ | Lb::CL | Lb::QU | Lb::CP | Lb::EX | Lb::IS | Lb::SY
                | Lb::BK | Lb::CR | Lb::LF | Lb::NL | Lb::ZW
        ),
    }
}

#[inline]
fn eval_context(
    st: &RuleState,
    right: Tok,
    text: &str,
    after_right: usize,
    opts: LineBreakOptions,
) -> bool {
    let left = st.prev;
    // LB14, LB15a, LB15b, LB15c, LB15d, LB16, LB17, LB18
    if left.lb == Lb::OP || st.lb15a_qu {
        return false;
    }
    if left.lb == Lb::SP {
        if matches!(st.sp_run, SpRun::Op | SpRun::QuPi) {
            return false; // LB14, LB15a
        }
        if right.lb == Lb::QU && right.is_pf {
            let n1 = peek_after(text, after_right, right.lb, opts).map(|(t, _)| t.lb);
            if is_lb15b_follow(n1) {
                return false; // LB15b
            }
        }
        if right.lb == Lb::IS {
            let n1 = peek_after(text, after_right, right.lb, opts).map(|(t, _)| t.lb);
            return n1 == Some(Lb::NU); // LB15c vs LB15d
        }
        if st.sp_run == SpRun::ClCp && right.lb == Lb::NS {
            return false; // LB16
        }
        if st.sp_run == SpRun::B2 && right.lb == Lb::B2 {
            return false; // LB17
        }
        return true; // LB18
    }
    if right.lb == Lb::QU && right.is_pf {
        let n1 = peek_after(text, after_right, right.lb, opts).map(|(t, _)| t.lb);
        if is_lb15b_follow(n1) {
            return false; // LB15b
        }
    }
    // LB19 & LB19a
    if (right.lb == Lb::QU && !right.is_pi) || (left.lb == Lb::QU && !left.is_pf) {
        return false;
    }
    if right.lb == Lb::QU {
        if !left.is_ea {
            return false;
        }
        let n1 = peek_after(text, after_right, right.lb, opts);
        if n1.is_none_or(|(t, _)| !t.is_ea) {
            return false;
        }
    }
    if left.lb == Lb::QU {
        if !right.is_ea || st.prev2.is_none_or(|p| !p.is_ea) {
            return false;
        }
    }
    // LB20
    if left.lb == Lb::CB || right.lb == Lb::CB {
        return true;
    }
    // LB20a
    if st.word_init_hy && matches!(right.lb, Lb::AL | Lb::HL) {
        return false;
    }
    // LB21
    if matches!(right.lb, Lb::BA | Lb::HH | Lb::HY | Lb::NS) || left.lb == Lb::BB {
        return false;
    }
    // LB21a
    if st.hl_hy && right.lb != Lb::HL {
        return false;
    }
    // LB21b, LB22, LB23, LB23a, LB24
    if (left.lb == Lb::SY && right.lb == Lb::HL)
        || right.lb == Lb::IN
        || (matches!(left.lb, Lb::AL | Lb::HL) && right.lb == Lb::NU)
        || (left.lb == Lb::NU && matches!(right.lb, Lb::AL | Lb::HL))
        || (left.lb == Lb::PR && matches!(right.lb, Lb::ID | Lb::EB | Lb::EM))
        || (matches!(left.lb, Lb::ID | Lb::EB | Lb::EM) && right.lb == Lb::PO)
        || (matches!(left.lb, Lb::PR | Lb::PO) && matches!(right.lb, Lb::AL | Lb::HL))
        || (matches!(left.lb, Lb::AL | Lb::HL) && matches!(right.lb, Lb::PR | Lb::PO))
    {
        return false;
    }
    // LB25
    if (st.nu == NuState::Close && matches!(right.lb, Lb::PO | Lb::PR))
        || (st.nu == NuState::Tail && matches!(right.lb, Lb::PO | Lb::PR | Lb::NU))
    {
        return false;
    }
    if matches!(left.lb, Lb::PR | Lb::PO) && right.lb == Lb::OP {
        if let Some((n1, p1)) = peek_after(text, after_right, right.lb, opts) {
            if n1.lb == Lb::NU {
                return false;
            }
            if n1.lb == Lb::IS
                && let Some((n2, _)) = peek_after(text, p1, n1.lb, opts)
                && n2.lb == Lb::NU
            {
                return false;
            }
        }
    }
    if matches!(left.lb, Lb::PR | Lb::PO | Lb::HY | Lb::IS) && right.lb == Lb::NU {
        return false;
    }
    // LB26, LB27, LB28
    if (left.lb == Lb::JL && matches!(right.lb, Lb::JL | Lb::JV | Lb::H2 | Lb::H3))
        || (matches!(left.lb, Lb::JV | Lb::H2) && matches!(right.lb, Lb::JV | Lb::JT))
        || (matches!(left.lb, Lb::JT | Lb::H3) && right.lb == Lb::JT)
        || (matches!(left.lb, Lb::JL | Lb::JV | Lb::JT | Lb::H2 | Lb::H3) && right.lb == Lb::PO)
        || (left.lb == Lb::PR && matches!(right.lb, Lb::JL | Lb::JV | Lb::JT | Lb::H2 | Lb::H3))
        || (matches!(left.lb, Lb::AL | Lb::HL) && matches!(right.lb, Lb::AL | Lb::HL))
    {
        return false;
    }
    // LB28a
    if (left.lb == Lb::AP && is_aksara_base(right))
        || (is_aksara_base(left) && matches!(right.lb, Lb::VF | Lb::VI))
        || (st.ak_vi && (right.lb == Lb::AK || right.is_dotted))
    {
        return false;
    }
    if is_aksara_base(left) && is_aksara_base(right) {
        if let Some((n1, _)) = peek_after(text, after_right, right.lb, opts)
            && n1.lb == Lb::VF
        {
            return false;
        }
    }
    // LB29, LB30, LB30a, LB30b, LB31
    if (left.lb == Lb::IS && matches!(right.lb, Lb::AL | Lb::HL))
        || (matches!(left.lb, Lb::AL | Lb::HL | Lb::NU) && right.lb == Lb::OP && !right.is_ea)
        || (left.lb == Lb::CP && !left.is_ea && matches!(right.lb, Lb::AL | Lb::HL | Lb::NU))
        || (left.lb == Lb::RI && right.lb == Lb::RI && st.ri_odd)
        || ((left.lb == Lb::EB || left.is_ext_pict_cn) && right.lb == Lb::EM)
    {
        return false;
    }
    true
}

#[derive(Clone, Debug)]
enum Inner<'a> {
    Anywhere(GraphemeBoundaries<'a>),
    Start {
        text: &'a str,
        opts: LineBreakOptions,
    },
    Scanning {
        text: &'a str,
        pos: usize,
        state: RuleState,
        opts: LineBreakOptions,
    },
    Done,
}

/// Zero-allocation iterator over UAX #14 + CSS Text 3 line break byte offsets (`0..=text.len()`).
///
/// Yields `0` once for an empty string (matching ICU4X's `LineSegmenter::segment_str`).
#[derive(Clone, Debug)]
pub struct LineBreakBoundaries<'a> {
    inner: Inner<'a>,
}

impl Iterator for LineBreakBoundaries<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        match &mut self.inner {
            Inner::Anywhere(iter) => iter.next(),
            Inner::Start { text, opts } => {
                let s = *text;
                let o = *opts;
                self.inner = match s.chars().next() {
                    Some(first) => Inner::Scanning {
                        text: s,
                        pos: first.len_utf8(),
                        state: RuleState::from_first(resolve_tok(first, o), o.word_option == LineBreakWordOption::BreakAll),
                        opts: o,
                    },
                    None => Inner::Done,
                };
                Some(0)
            }
            Inner::Scanning {
                text,
                pos,
                state,
                opts,
            } => {
                let s = *text;
                let o = *opts;
                while *pos < s.len() {
                    let cur_pos = *pos;
                    let ch = s[cur_pos..].chars().next()?;
                    let after = cur_pos + ch.len_utf8();
                    *pos = after;
                    let mut right = resolve_tok(ch, o);
                    let raw_zwj = right.is_zwj;
                    let left_lb = state.prev.lb;

                    // LB9: X (CM | ZWJ)* -> X for non-barrier bases.
                    if matches!(right.lb, Lb::CM | Lb::ZWJ) && !is_lb9_barrier(left_lb) {
                        state.after_zwj = raw_zwj;
                        continue;
                    }
                    apply_lb10(&mut right, o.word_option == LineBreakWordOption::BreakAll);

                    // LB4..LB8a
                    let is_break = if matches!(left_lb, Lb::BK | Lb::LF | Lb::NL) {
                        true
                    } else if left_lb == Lb::CR {
                        right.lb != Lb::LF
                    } else if matches!(
                        right.lb,
                        Lb::BK | Lb::CR | Lb::LF | Lb::NL | Lb::SP | Lb::ZW
                    ) {
                        false
                    } else if state.sp_run == SpRun::Zw {
                        true // LB8: ZW SP* ÷
                    } else if state.after_zwj
                        || left_lb == Lb::WJ
                        || right.lb == Lb::WJ
                        || (o.word_option == LineBreakWordOption::KeepAll
                            && state.prev.is_keep_all
                            && right.is_keep_all)
                        || (o.word_option == LineBreakWordOption::KeepHangul
                            && (state.prev.is_pe || state.prev.is_pf || state.prev.is_han)
                            && right.is_hangul)
                    {
                        false // LB8a (ZWJ ×), non-tailorable LB11 (WJ), or CSS keep-all
                    } else if matches!(
                        o.strictness,
                        LineBreakStrictness::Normal | LineBreakStrictness::Loose
                    ) && allows_css_tailored_break(state, right, s, after, o)
                    {
                        true
                    } else {
                        match pair_cell(left_lb, right.lb) {
                            0 => true,
                            1 => false,
                            _ => eval_context(state, right, s, after, o),
                        }
                    };

                    state.advance_token(right, raw_zwj);
                    if is_break {
                        return Some(cur_pos);
                    }
                }
                let end = s.len();
                self.inner = Inner::Done;
                Some(end)
            }
            Inner::Done => None,
        }
    }
}

/// Returns a zero-allocation iterator over line break opportunities (`0..=text.len()`).
#[inline]
pub fn line_break_boundaries(text: &str, opts: LineBreakOptions) -> LineBreakBoundaries<'_> {
    if opts.strictness == LineBreakStrictness::Anywhere {
        LineBreakBoundaries {
            inner: Inner::Anywhere(grapheme_boundaries(text)),
        }
    } else {
        LineBreakBoundaries {
            inner: Inner::Start { text, opts },
        }
    }
}
