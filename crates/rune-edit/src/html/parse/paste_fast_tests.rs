use std::cell::Cell;
use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use super::marks::PILL_SLOT;
use super::scratch::{ACTIVE_TRIM_CAP, HTML_PARSE_HOOKS_REGISTERED, HTML_PARSE_REST_EPOCH, HTML_PARSE_SCRATCH, HtmlParseScratchGuard, MAX_RETAINED_CAP, release_html_parse_scratch, trim_html_parse_scratch};
use super::*;
use crate::Mark;
use crate::html::{color::{parse_css_color, parse_font_color}, is_safe_href};

type RefSpan = (usize, usize, usize, usize);
type ParkedPtrs = (*const TagFrame, *const ListKind, *const Mark, *const (u8, Mark));

#[derive(Default)]
struct RefMarks { active: Vec<(Mark, usize)>, ranges: Vec<MarkRange>, added: Vec<Mark>, suppressed: Vec<Mark> }

impl RefMarks {
    fn flush(&mut self, pos: usize, in_pre: usize) {
        for (mark, start) in &mut self.active {
            if in_pre == 0 && *start < pos { self.ranges.push(MarkRange { start: *start, end: pos, mark: mark.clone() }); }
            *start = pos;
        }
    }
    fn open(&mut self, tag: Option<KnownTag>, attrs: &str, pos: usize, in_pre: usize, keep_pills: bool) -> RefSpan {
        let (mut add, mut sup): (Vec<Mark>, Vec<Mark>) = (Vec::new(), Vec::new());
        let has_attrs = !attrs.trim_ascii().is_empty();
        match tag {
            Some(KnownTag::B | KnownTag::Strong) => add.push(Mark::Bold),
            Some(KnownTag::I | KnownTag::Em) => add.push(Mark::Italic),
            Some(KnownTag::U | KnownTag::Ins) => add.push(Mark::Underline),
            Some(KnownTag::S | KnownTag::Del | KnownTag::Strike) => add.push(Mark::Strike),
            Some(KnownTag::Code) if in_pre == 0 => add.push(Mark::Code),
            Some(KnownTag::A) if has_attrs => if let Some(h) = extract_attr(attrs, "href") && is_safe_href(&h) { add.push(Mark::Link(h.trim().to_owned())); },
            Some(KnownTag::Span) if has_attrs && keep_pills => if let Some(id) = extract_attr(attrs, "data-pill") { add.push(Mark::Pill(id.into_owned())); },
            Some(KnownTag::Font) if has_attrs => if let Some(c) = extract_attr(attrs, "color").and_then(|v| parse_font_color(&v)) { add.push(Mark::Color(c)); },
            _ => {}
        }
        if has_attrs && let Some(style) = extract_attr(attrs, "style") {
            ref_parse_style(&style, &mut add, &mut sup);
            add.retain(|m| !sup.iter().any(|r| r.same_kind(m)));
        }
        let mut k = 0;
        while k < add.len() { if add[k + 1..].iter().any(|l| l.same_kind(&add[k])) { add.remove(k); } else { k += 1; } }
        let (a0, s0) = (self.added.len(), self.suppressed.len());
        for rem in sup {
            if let Some(idx) = self.active.iter().position(|(m, _)| m.same_kind(&rem)) {
                let (pm, ps) = self.active.remove(idx);
                if in_pre == 0 && ps < pos { self.ranges.push(MarkRange { start: ps, end: pos, mark: pm.clone() }); }
                self.suppressed.push(pm);
            }
        }
        for m in add {
            if let Some(idx) = self.active.iter().position(|(am, _)| am.same_kind(&m)) {
                if self.active[idx].0 != m {
                    let (om, os) = self.active.remove(idx);
                    if in_pre == 0 && os < pos { self.ranges.push(MarkRange { start: os, end: pos, mark: om.clone() }); }
                    self.suppressed.push(om); self.active.push((m.clone(), pos)); self.added.push(m);
                }
            } else { self.active.push((m.clone(), pos)); self.added.push(m); }
        }
        (a0, self.added.len(), s0, self.suppressed.len())
    }
    fn close(&mut self, tm: RefSpan, pos: usize, in_pre: usize) {
        for m in self.added.drain(tm.0..tm.1).rev() {
            if let Some(idx) = self.active.iter().rposition(|(am, _)| *am == m) {
                let (em, es) = self.active.remove(idx);
                if in_pre == 0 && es < pos { self.ranges.push(MarkRange { start: es, end: pos, mark: em }); }
            }
        }
        for s in self.suppressed.drain(tm.2..tm.3) {
            if !self.active.iter().any(|(am, _)| am.same_kind(&s)) { self.active.push((s, pos)); }
        }
    }
}

fn ref_parse_style(style: &str, add: &mut Vec<Mark>, rem: &mut Vec<Mark>) {
    for decl in style.split(';') {
        let Some((p, v)) = decl.split_once(':') else { continue };
        let (p, v) = (p.trim(), v.trim());
        if p.eq_ignore_ascii_case("font-weight") {
            let t = v.split_whitespace().next().unwrap_or("");
            let w = t.parse::<f32>().ok();
            if t.eq_ignore_ascii_case("bold") || t.eq_ignore_ascii_case("bolder") || w.is_some_and(|x| x >= 600.0) { add.push(Mark::Bold); }
            else if t.eq_ignore_ascii_case("normal") || t.eq_ignore_ascii_case("lighter") || w.is_some_and(|x| x < 600.0) { rem.push(Mark::Bold); }
        } else if p.eq_ignore_ascii_case("font-style") {
            let t = v.split_whitespace().next().unwrap_or("");
            if t.eq_ignore_ascii_case("italic") || t.eq_ignore_ascii_case("oblique") { add.push(Mark::Italic); }
            else if t.eq_ignore_ascii_case("normal") { rem.push(Mark::Italic); }
        } else if p.eq_ignore_ascii_case("text-decoration") || p.eq_ignore_ascii_case("text-decoration-line") {
            for t in v.split_whitespace() {
                if t.eq_ignore_ascii_case("underline") { add.push(Mark::Underline); }
                else if t.eq_ignore_ascii_case("line-through") { add.push(Mark::Strike); }
                else if t.eq_ignore_ascii_case("none") { rem.push(Mark::Underline); rem.push(Mark::Strike); }
            }
        } else if p.eq_ignore_ascii_case("color") && let Some(hex) = parse_css_color(v) { add.push(Mark::Color(hex)); }
    }
}

fn ref_def_blk(ls: &[ListKind], ip: usize, iq: usize, il: usize) -> Block {
    if ip > 0 { Block::Code }
    else if il > 0 && let Some(&k) = ls.last() {
        let lv = (ls.len() - 1).min(MAX_LIST_LEVEL as usize) as u8;
        match k { ListKind::Bullet => Block::Bullet(lv), ListKind::Numbered => Block::Numbered(lv) }
    } else if iq > 0 { Block::Quote } else { Block::Paragraph }
}

fn ref_parse_html(html: &str, keep_pills: bool) -> TextEdit {
    let (mut text, mut marks, mut blocks, mut sb) = (String::new(), RefMarks::default(), vec![Block::Paragraph], Vec::new());
    let (mut stack, mut known_open, mut custom_open, mut ls): (Vec<(TagKey, RefSpan)>, [u16; KNOWN_TAG_COUNT], HashMap<TagName, usize>, Vec<ListKind>) =
        (Vec::new(), [0; KNOWN_TAG_COUNT], HashMap::new(), Vec::new());
    let (mut ip, mut iq, mut il, mut lhb, mut lo, mut lhc) = (0usize, 0usize, 0usize, false, false, false);
    let mut def_br: Option<(usize, usize)> = None;
    fn start_p(t: &mut String, bs: &mut Vec<Block>, ms: &mut RefMarks, l: &mut (bool, bool, bool), blk: Block, ip: usize) {
        if (!l.0 || l.1) && !l.2 { if let Some(last) = bs.last_mut() { *last = blk; } (l.0, l.1) = (true, true); return; }
        ms.flush(t.len(), ip); t.push('\n'); bs.push(blk); ms.flush(t.len(), 1); *l = (true, true, false);
    }
    fn push_br(t: &mut String, bs: &mut Vec<Block>, sb: &mut Vec<u32>, ms: &mut RefMarks, ip: usize) {
        ms.flush(t.len(), ip); let blk = bs.last().copied().unwrap_or(Block::Paragraph);
        t.push('\n'); bs.push(blk); if ip == 0 { sb.push((bs.len() - 1) as u32); } ms.flush(t.len(), 1);
    }
    let (bytes, mut i) = (html.as_bytes(), 0usize);
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if html[i..].starts_with("<!--") { if let Some(e) = html[i + 4..].find("-->") { i += e + 7; continue; } break; }
            if html[i..].starts_with("<!") || html[i..].starts_with("<?") { if let Some(e) = html[i + 2..].find('>') { i += e + 3; continue; } break; }
            let Some(ca) = find_tag_end(&html[i + 1..]) else { text.push_str(&decode_entities_cow(&html[i..])); break; };
            let raw_tag = html[i + 1..i + 1 + ca].trim();
            i += ca + 2;
            if raw_tag.is_empty() { continue; }
            let closing = raw_tag.starts_with('/');
            let body = if closing { raw_tag.trim_start_matches('/').trim_end_matches('/').trim() } else { raw_tag };
            let te = body.find(|c: char| c.is_whitespace() || c == '/').unwrap_or(body.len());
            let (raw_name, raw_attrs) = (&body[..te], &body[te..]);
            let known = KnownTag::from_ascii_ci(raw_name);
            let (attrs, slash) = if closing { (raw_attrs, false) } else { split_trailing_slash(raw_attrs) };
            let self_closing = known.is_some_and(KnownTag::is_void) || slash;
            if !closing && let Some(pat) = known.and_then(KnownTag::rawtext_end) {
                if !self_closing {
                    let (mut s, mut found) = (i, None);
                    while s + pat.len() < bytes.len() {
                        let a = s + pat.len();
                        if bytes[s..a].eq_ignore_ascii_case(pat) && (matches!(bytes[a], b'>' | b'/') || bytes[a].is_ascii_whitespace()) {
                            found = bytes[a..].iter().position(|&b| b == b'>').map(|g| a + g + 1); break;
                        }
                        s += 1;
                    }
                    i = found.unwrap_or(bytes.len());
                }
                continue;
            }
            if !closing && known == Some(KnownTag::Br) {
                if def_br == Some((text.len(), blocks.len())) { push_br(&mut text, &mut blocks, &mut sb, &mut marks, ip); (lhb, lo) = (true, true); }
                def_br = None;
                if ip > 0 { push_br(&mut text, &mut blocks, &mut sb, &mut marks, ip); lhc = false; }
                else { def_br = Some((text.len(), blocks.len())); (lhb, lo, lhc) = (true, true, true); }
                continue;
            }
            if !closing && known == Some(KnownTag::Img) { continue; }
            if !closing && self_closing {
                if known == Some(KnownTag::Hr) && ip == 0 {
                    def_br = None; let mut st = (lhb, lo, lhc); start_p(&mut text, &mut blocks, &mut marks, &mut st, Block::Rule, ip); (lhb, lo, lhc) = (true, false, true);
                }
                continue;
            }
            if !closing && stack.len() >= MAX_DEPTH { continue; }
            if !closing {
                let blk = match known {
                    Some(k @ (KnownTag::Ul | KnownTag::Ol)) => { ls.push(if k == KnownTag::Ul { ListKind::Bullet } else { ListKind::Numbered }); if lhc { lo = false; } None }
                    Some(KnownTag::Li) => { il += 1; Some(ref_def_blk(&ls, ip, iq, il)) }
                    Some(KnownTag::Blockquote) => { iq += 1; Some(ref_def_blk(&ls, ip, iq, il)) }
                    Some(KnownTag::Pre) => { ip += 1; Some(Block::Code) }
                    Some(KnownTag::P | KnownTag::Div) => Some(ref_def_blk(&ls, ip, iq, il)),
                    Some(k @ (KnownTag::H1 | KnownTag::H2 | KnownTag::H3 | KnownTag::H4 | KnownTag::H5 | KnownTag::H6)) => Some(if ip > 0 { Block::Code } else { Block::Heading(k as u8 - KnownTag::H1 as u8 + 1) }),
                    _ => None,
                };
                if let Some(b) = blk { let mut st = (lhb, lo, lhc); start_p(&mut text, &mut blocks, &mut marks, &mut st, b, ip); (lhb, lo, lhc) = st; }
                let tm = marks.open(known, attrs, text.len(), ip, keep_pills);
                let tag = match known {
                    Some(k) => { known_open[k as usize] = known_open[k as usize].saturating_add(1); TagKey::Known(k) }
                    None => { let tn = TagName::new_lower(raw_name); *custom_open.entry(tn.clone()).or_insert(0) += 1; TagKey::Custom(tn) }
                };
                stack.push((tag, tm));
            } else {
                let pos = text.len();
                let fi = match known {
                    Some(k) => (known_open[k as usize] > 0).then(|| stack.iter().rposition(|(t, _)| matches!(t, TagKey::Known(x) if *x == k))).flatten(),
                    None => {
                        let (mut b, mut o) = ([0u8; 32], String::new()); let t = lower_ascii(raw_name, &mut b, &mut o);
                        custom_open.get(t).is_some_and(|&n| n > 0).then(|| stack.iter().rposition(|(tk, _)| matches!(tk, TagKey::Custom(n) if n.as_str() == t))).flatten()
                    }
                };
                if let Some(fi) = fi {
                    while stack.len() > fi {
                        let Some((tag, tm)) = stack.pop() else { break };
                        match &tag {
                            TagKey::Known(k) => known_open[*k as usize] = known_open[*k as usize].saturating_sub(1),
                            TagKey::Custom(n) => if let Some(c) = custom_open.get_mut(n) { *c = c.saturating_sub(1); },
                        }
                        marks.close(tm, pos, ip);
                        if let TagKey::Known(k) = tag {
                            match k {
                                KnownTag::Ul | KnownTag::Ol => { ls.pop(); lo = false; }
                                KnownTag::Li => { il = il.saturating_sub(1); lo = false; }
                                KnownTag::Blockquote => { iq = iq.saturating_sub(1); lo = false; }
                                KnownTag::Pre => { ip = ip.saturating_sub(1); lo = false; }
                                KnownTag::P | KnownTag::Div | KnownTag::H1 | KnownTag::H2 | KnownTag::H3 | KnownTag::H4 | KnownTag::H5 | KnownTag::H6 => lo = false,
                                _ => {}
                            }
                        }
                    }
                }
            }
        } else {
            let nl = html[i..].find('<').map_or(bytes.len(), |o| i + o);
            let decoded = decode_entities_cow(&html[i..nl]);
            i = nl;
            if ip > 0 {
                let mut chs = decoded.chars().peekable();
                while let Some(c) = chs.next() {
                    if c == '\r' && chs.peek() == Some(&'\n') { continue; }
                    if c == '\r' { text.push('\n'); blocks.push(Block::Code); (lhb, lo, lhc) = (true, false, false); }
                    else if c == '\n' && lo && !lhc { lo = false; }
                    else if c == '\n' { text.push('\n'); blocks.push(Block::Code); (lhb, lo, lhc) = (true, false, false); }
                    else if c == '\t' || !c.is_control() { text.push(c); (lhb, lo, lhc) = (true, false, true); }
                }
            } else {
                let db = decoded.as_bytes();
                let ws_end = db.iter().take_while(|&&b| is_ascii_flow_ws(b)).count();
                let all_ws = db.get(ws_end).is_none_or(|&b| b >= 0x80 && decoded[ws_end..].chars().all(char::is_whitespace));
                if !lo && all_ws && (!lhb || lhc) { continue; }
                if lo && !lhc && all_ws && i < bytes.len() && html[i..].starts_with('<') {
                    let rt = html[i + 1..].trim_start();
                    let ne = rt.as_bytes().iter().take(MAX_KNOWN_TAG_LEN).position(|&b| b >= 0x80 || is_ascii_flow_ws(b) || b == b'>' || b == b'/').unwrap_or(rt.len().min(MAX_KNOWN_TAG_LEN));
                    if rt[ne..].starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/') && KnownTag::from_ascii_ci(&rt[..ne]).is_some_and(KnownTag::is_block_child) { continue; }
                }
                if !lo && !decoded.is_empty() && (!lhb || lhc) {
                    let blk = ref_def_blk(&ls, ip, iq, il);
                    if !lhb { if let Some(last) = blocks.last_mut() { *last = blk; } (lhb, lo) = (true, true); }
                    else if !all_ws { let mut st = (lhb, lo, lhc); start_p(&mut text, &mut blocks, &mut marks, &mut st, blk, ip); (lhb, lo, lhc) = st; }
                }
                if all_ws && def_br == Some((text.len(), blocks.len())) { continue; }
                if !all_ws { if def_br == Some((text.len(), blocks.len())) { push_br(&mut text, &mut blocks, &mut sb, &mut marks, ip); } def_br = None; }
                if append_flow_text(&decoded, ws_end, &mut text) { (lhb, lo, lhc) = (true, true, true); }
            }
        }
    }
    marks.flush(text.len(), ip);
    if blocks.len() > 1 && blocks.last() == Some(&Block::Code) && text.ends_with('\n') && !sb.contains(&((blocks.len() - 1) as u32)) { text.pop(); blocks.pop(); }
    TextEdit::from_parsed_html(text, marks.ranges, blocks, sb)
}

fn assert_parity(html: &str, keep_pills: bool) {
    let (fast, slow) = (parse_html_with(html, keep_pills, None), ref_parse_html(html, keep_pills));
    assert_eq!((&fast.text, fast.marks(), fast.blocks(), fast.soft_breaks()), (&slow.text, slow.marks(), slow.blocks(), slow.soft_breaks()), "len={}", html.len());
}

#[test]
fn swar_pre_bulk_and_rawtext_100kb_match_ref() {
    for lo in 0u8..=255 { for hi in 0u8..=255 {
        let w = u64::from(lo) | (u64::from(hi) << 8) | 0x4141_4141_4141_0000;
        let e = (if matches!(lo, 0x20..=0x7e | b'\t') { 0u64 } else { 0x80 }) | (if matches!(hi, 0x20..=0x7e | b'\t') { 0 } else { 0x8000 });
        assert_eq!(swar_non_pre_bulk(w), e);
    } }
    for lane in 0usize..8 { for b in [0x00u8, 0x08, 0x09, 0x0a, 0x0d, 0x1f, 0x20, 0x3c, 0x7e, 0x7f, 0x80, 0xff] {
        let mut buf = [b'x'; 8]; buf[lane] = b; let w = u64::from_le_bytes(buf);
        assert_eq!(swar_non_pre_bulk(w), if matches!(b, 0x20..=0x7e | b'\t') { 0 } else { 0x80u64 << (lane * 8) });
        assert_eq!(swar_eq(w, b'<'), if b == b'<' { 0x80u64 << (lane * 8) } else { 0 });
    } }
    let chunk = r##"/* </stylex> </scripture> </header> café 😀 << */ body{color:#123;}"##;
    let mut big = String::from("<style>");
    while big.len() < 100 * 1024 { big.push_str(chunk); }
    big.push_str("</STYLE   ><p>ok</p><script>"); big.push_str(&chunk.repeat(64));
    big.push_str("</scripture></script><b>end</b><head></headx></head/><i>tail</i>");
    assert_parity(&big, true);
    for e in ["<style></style", "<style></style   ", "<script>a<b</scripture>x", "<head>😀</head>ok"] { assert_parity(e, true); }
}

#[test]
fn pre_5000_spans_controls_and_crossings_match_ref() {
    let mut code = String::from("<pre>\r\n");
    for n in 0usize..5_000 {
        code.push_str(if n % 17 == 0 { "<span style=\"color:#d93025\">\tlet\x00\x7f\u{0085}\u{00a0}😀</span>\r\n" }
            else if n % 19 == 0 { "<span style=\"color:#0b8043\">x</span>\r" }
            else { r##"<span class="k">tok</span> "## });
    }
    code.push_str("</pre><p>after</p>");
    assert_parity(&code, true);
    let mut ctrl = String::from("<pre>");
    for b in 0u8..=0x1f { ctrl.push(b as char); }
    for cp in [0x7fu32, 0x80, 0x85, 0x9f, 0xa0, 0x2003, 0x1f680] { if let Some(c) = char::from_u32(cp) { ctrl.push(c); } }
    ctrl.push_str("</pre>");
    assert_parity(&ctrl, true);
    for html in ["<pre>\nlead</pre>", "<pre>\r\nlead</pre>", "<pre>\rlead</pre>", "<pre>\r\r\nlead</pre>", "<pre>\x00\x7f\u{0085}\nlead</pre>", "<pre>\u{00a0}\nkeep</pre>", "<pre>\t\nkeep</pre>",
        "<pre>\r<span>\n</span></pre>", "<pre><br>a</pre>", "<pre><b>unclosed", "<b><pre>code</pre>after</b>", "<b>before<pre>code</pre>after</b>",
        r##"<b>before<pre><b style="font-weight:normal">code</b></pre>after</b>"##, "<b><pre>code</b>after</pre>", "<b><pre></pre>after</b>", "<b><pre>x<br></pre>after</b>",
        "<b><pre>x</pre><unclosed\ny", "<pre>a<pre>b</pre><span>c</span></pre>d", r##"<span data-pill="p1"><pre>x</pre></span>"##, r##"<pre><span data-pill="p1">x</span></pre>"##] { assert_parity(html, true); }
}

#[test]
fn inline_marks_eight_slots_suppress_and_last_wins_match_ref() {
    let all = [Mark::Bold, Mark::Italic, Mark::Underline, Mark::Strike, Mark::Code,
        Mark::Link(String::new()), Mark::Pill(String::new()), Mark::Color(String::new())];
    for (idx, m) in all.iter().enumerate() { assert_eq!(m.kind_order() as usize, idx); }
    assert_eq!(Mark::Pill(String::new()).kind_order() as usize, PILL_SLOT);
    assert_eq!(TextEdit::from_html_with_images(r##"<span data-pill="p"><img src="https://a.test/x.png" alt="no">ok</span>"##, |_, a| Some(HtmlPill::from_alt("i", a))).text, "ok");
    for html in [
        r##"<b style="font-weight:normal; color:red; color:blue">gdocs</b>"##,
        r##"<b style="font-weight:normal; font-weight:bold">order</b>"##,
        r##"<b style="font-weight:bold; font-weight:normal">rev</b>"##,
        r##"<u style="text-decoration: underline none line-through">td</u>"##,
        r##"<font color="red" style="color:#00ff00">fc</font>"##,
        r##"<span style="color:#ff0000">a<span style="color:#0000ff">b</span>c</span>"##,
        r##"<a href="https://a.test">1<a href="#frag">2</a>3</a>"##,
        r##"<span data-pill="p1">x<span data-pill="p2">y</span>z</span>"##,
        r##"<b><i><u><s><code><a href="https://e.test"><span data-pill="p"><span style="color:#123456">all8</span></span></a></code></s></u></i></b>"##,
        r##"<b><span><b>dup</b></span><i><em style="font-style:normal">plain</em>back</i></b>"##,
        r##"<b>a<b style="font-weight:400">b</b>c</b>"##, r##"<span class="noop">plain</span><p><i>1<b>2</i>3</b></p>"##,
    ] { assert_parity(html, true); assert_parity(html, false); }
}

fn ptrs_of(s: &HtmlParseScratch) -> ParkedPtrs { (s.stack.as_ptr(), s.list_stack.as_ptr(), s.added_arena.as_ptr(), s.suppressed_arena.as_ptr()) }
fn parked_ptrs() -> Option<ParkedPtrs> { HTML_PARSE_SCRATCH.with(|c| c.borrow().as_ref().map(ptrs_of)) }
fn reserve_all(s: &mut HtmlParseScratch, n: usize) { s.stack.reserve(n); s.list_stack.reserve(n); s.added_arena.reserve(n); s.suppressed_arena.reserve(n); }
fn assert_caps_le(cap: usize) {
    HTML_PARSE_SCRATCH.with(|c| if let Some(s) = c.borrow().as_ref() {
        assert!(s.stack.capacity() <= cap && s.list_stack.capacity() <= cap && s.added_arena.capacity() <= cap && s.suppressed_arena.capacity() <= cap);
    });
}

#[test]
fn tls_lifecycle_reuse_caps_trim_and_rest() {
    release_html_parse_scratch();
    drop(HtmlParseScratchGuard::checkout());
    assert!(HTML_PARSE_HOOKS_REGISTERED.with(Cell::get) && parked_ptrs().is_none());
    let small = { let mut g = HtmlParseScratchGuard::checkout(); reserve_all(&mut g.scratch, 8); ptrs_of(&g.scratch) };
    assert_eq!(parked_ptrs(), Some(small));
    assert_eq!(parse_html_with(r##"<ul><li><b><b style="font-weight:normal">x</b></b></li></ul>"##, true, None).text, "x");
    assert_eq!(parked_ptrs(), Some(small));
    run_thread_trim_hooks();
    HTML_PARSE_SCRATCH.with(|c| {
        let b = c.borrow(); let s = b.as_ref().expect("small scratch kept after trim");
        assert!(s.stack.is_empty() && s.list_stack.is_empty() && s.added_arena.is_empty() && s.suppressed_arena.is_empty());
        assert!(s.stack.capacity() >= 8 && s.added_arena.capacity() >= 8);
    });
    assert_caps_le(ACTIVE_TRIM_CAP);
    assert_eq!(parked_ptrs(), Some(small));
    { let mut g = HtmlParseScratchGuard::checkout(); reserve_all(&mut g.scratch, MAX_RETAINED_CAP * 2); }
    assert_caps_le(MAX_RETAINED_CAP);
    run_thread_trim_hooks(); assert_caps_le(ACTIVE_TRIM_CAP);
    run_thread_rest_hooks(); assert!(parked_ptrs().is_none());
}

#[test]
fn tls_epoch_reentrancy_and_borrow_contention() {
    for hook in [release_html_parse_scratch as fn(), trim_html_parse_scratch as fn()] {
        for drop_a_first in [true, false] {
            release_html_parse_scratch();
            let mut a = HtmlParseScratchGuard::checkout(); a.scratch.stack.reserve(8);
            let before = HTML_PARSE_REST_EPOCH.with(Cell::get); hook();
            assert_ne!(HTML_PARSE_REST_EPOCH.with(Cell::get), before);
            let mut b = HtmlParseScratchGuard::checkout(); b.scratch.stack.reserve(16);
            let ptr_b = b.scratch.stack.as_ptr();
            if drop_a_first { drop(a); assert!(parked_ptrs().is_none()); drop(b); } else { drop(b); drop(a); }
            assert_eq!(parked_ptrs().map(|p| p.0), Some(ptr_b));
        }
    }
    release_html_parse_scratch();
    let p0 = { let mut g = HtmlParseScratchGuard::checkout(); g.scratch.stack.reserve(8); g.scratch.stack.as_ptr() };
    let g1 = HtmlParseScratchGuard::checkout(); let mut g2 = HtmlParseScratchGuard::checkout(); g2.scratch.stack.reserve(8);
    let p2 = g2.scratch.stack.as_ptr(); assert!(g1.scratch.stack.as_ptr() == p0 && p2 != p0);
    drop(g2); drop(g1); assert_eq!(parked_ptrs().map(|p| p.0), Some(p2));
    assert_eq!(TextEdit::from_html_with_images(r##"<p><img src="https://a.test/1.png" alt="ok"></p>"##, |_, alt| {
        assert_eq!(TextEdit::from_html("<b>inner</b>").text, "inner"); Some(HtmlPill::from_alt("i:1", alt))
    }).text, "ok");
    let saved = parked_ptrs();
    HTML_PARSE_SCRATCH.with(|c| {
        let borrow = c.borrow_mut();
        assert_eq!(TextEdit::from_html("<b>contended</b>").text, "contended");
        let mut g = HtmlParseScratchGuard::checkout(); g.scratch.stack.reserve(8); drop(g);
        trim_html_parse_scratch(); release_html_parse_scratch(); drop(borrow);
    });
    assert_eq!(parked_ptrs(), saved);
    release_html_parse_scratch();
}

#[cfg(panic = "unwind")]
#[test]
fn tls_unwind_discards_checked_out_scratch() {
    release_html_parse_scratch();
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| { let mut g = HtmlParseScratchGuard::checkout(); reserve_all(&mut g.scratch, 8); panic!("unwind"); })).is_err() && parked_ptrs().is_none());
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| TextEdit::from_html_with_images(r##"<p><b><img src="https://a.test/1.png"></b></p>"##, |_, _| panic!("cb")))).is_err() && parked_ptrs().is_none());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tls_is_isolated_across_threads() {
    release_html_parse_scratch();
    let pm = { let mut g = HtmlParseScratchGuard::checkout(); g.scratch.stack.reserve(8); g.scratch.stack.as_ptr() };
    std::thread::spawn(|| {
        assert!(parked_ptrs().is_none());
        assert_eq!(TextEdit::from_html("<b>worker</b>").text, "worker");
        assert!(parked_ptrs().is_some());
        release_html_parse_scratch(); assert!(parked_ptrs().is_none());
    }).join().expect("worker joined");
    assert_eq!(parked_ptrs().map(|p| p.0), Some(pm));
    release_html_parse_scratch();
}
