#![allow(dead_code)]

use rune_font::{OutlineSink, Tag, tags};

#[derive(Debug, PartialEq)]
pub enum Cmd {
    Move(f32, f32),
    Line(f32, f32),
    Quad(f32, f32, f32, f32),
    Curve(f32, f32, f32, f32, f32, f32),
    Close,
}

#[derive(Default)]
pub struct Sink {
    pub cmds: Vec<Cmd>,
}

impl OutlineSink for Sink {
    fn move_to(&mut self, x: f32, y: f32) {
        self.cmds.push(Cmd::Move(x, y));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.cmds.push(Cmd::Line(x, y));
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.cmds.push(Cmd::Quad(cx, cy, x, y));
    }
    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        self.cmds.push(Cmd::Curve(c1x, c1y, c2x, c2y, x, y));
    }
    fn close(&mut self) {
        self.cmds.push(Cmd::Close);
    }
}

pub fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.05
}

pub fn load_deflated(rel: &str) -> Vec<u8> {
    let path = format!("{}/../{rel}", env!("CARGO_MANIFEST_DIR"));
    let compressed = std::fs::read(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    rune_deflate::decompress_raw(&compressed).unwrap_or_else(|e| panic!("inflate {path}: {e}"))
}

pub fn load_repo(rel: &str) -> Vec<u8> {
    let path = format!("{}/../../{rel}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {path}: {e}"))
}

pub fn pu16(o: &mut Vec<u8>, v: u16) {
    o.extend_from_slice(&v.to_be_bytes());
}
pub fn pi16(o: &mut Vec<u8>, v: i16) {
    o.extend_from_slice(&v.to_be_bytes());
}
pub fn pu24(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&[(v >> 16) as u8, (v >> 8) as u8, v as u8]);
}
pub fn pu32(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_be_bytes());
}
pub fn pi32(o: &mut Vec<u8>, v: i32) {
    o.extend_from_slice(&v.to_be_bytes());
}

pub fn build_sfnt(version: u32, mut tables: Vec<(Tag, Vec<u8>)>) -> Vec<u8> {
    tables.sort_unstable_by_key(|(t, _)| t.to_u32());
    let mut out = Vec::new();
    pu32(&mut out, version);
    pu16(&mut out, tables.len() as u16);
    for _ in 0..3 {
        pu16(&mut out, 0);
    }
    let mut off = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(&tag.to_bytes());
        pu32(&mut out, 0);
        pu32(&mut out, off as u32);
        pu32(&mut out, data.len() as u32);
        off += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

pub fn base_tables(num_glyphs: u16, cmap_entries: &[(char, u16)], advances: &[u16]) -> Vec<(Tag, Vec<u8>)> {
    let mut head = vec![0u8; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    let mut hhea = vec![0u8; 36];
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
    let mut maxp = Vec::new();
    pu32(&mut maxp, 0x0000_5000);
    pu16(&mut maxp, num_glyphs);
    let mut hmtx = Vec::new();
    for i in 0..num_glyphs as usize {
        pu16(&mut hmtx, advances.get(i).copied().unwrap_or(500));
        pi16(&mut hmtx, 10);
    }
    let mut sorted = cmap_entries.to_vec();
    sorted.sort_unstable_by_key(|(c, _)| *c as u32);
    let mut sub12 = Vec::new();
    pu16(&mut sub12, 12);
    pu16(&mut sub12, 0);
    pu32(&mut sub12, (16 + sorted.len() * 12) as u32);
    pu32(&mut sub12, 0);
    pu32(&mut sub12, sorted.len() as u32);
    for (ch, gid) in sorted {
        pu32(&mut sub12, ch as u32);
        pu32(&mut sub12, ch as u32);
        pu32(&mut sub12, gid as u32);
    }
    let mut cmap = Vec::new();
    pu16(&mut cmap, 0);
    pu16(&mut cmap, 1);
    pu16(&mut cmap, 3);
    pu16(&mut cmap, 10);
    pu32(&mut cmap, 12);
    cmap.extend_from_slice(&sub12);
    vec![
        (tags::HEAD, head),
        (tags::HHEA, hhea),
        (tags::MAXP, maxp),
        (tags::HMTX, hmtx),
        (tags::CMAP, cmap),
    ]
}

/// 1-axis ItemVariationStore: regions `[0, 1, 1]` and `[0.5, 1, 1]`,
/// `ItemVariationData[0]` -> `[region 0]`, `ItemVariationData[1]` -> `[region 0, region 1]`.
pub fn build_ivs(d0: &[i16], d1: &[(i16, i16)]) -> Vec<u8> {
    let mut rl = Vec::new();
    for v in [1u16, 2] {
        pu16(&mut rl, v);
    }
    for v in [0i16, 16384, 16384, 8192, 16384, 16384] {
        pi16(&mut rl, v);
    }
    let mut sub0 = Vec::new();
    for v in [d0.len() as u16, 1, 1, 0] {
        pu16(&mut sub0, v);
    }
    for &v in d0 {
        pi16(&mut sub0, v);
    }
    let mut sub1 = Vec::new();
    for v in [d1.len() as u16, 2, 2, 0, 1] {
        pu16(&mut sub1, v);
    }
    for &(a, b) in d1 {
        pi16(&mut sub1, a);
        pi16(&mut sub1, b);
    }
    let mut out = Vec::new();
    pu16(&mut out, 1);
    pu32(&mut out, 16);
    pu16(&mut out, 2);
    let s0_off = 16 + rl.len();
    pu32(&mut out, s0_off as u32);
    pu32(&mut out, (s0_off + sub0.len()) as u32);
    out.extend_from_slice(&rl);
    out.extend_from_slice(&sub0);
    out.extend_from_slice(&sub1);
    out
}

pub fn cff_dict_int(o: &mut Vec<u8>, v: i32) {
    if (-107..=107).contains(&v) {
        o.push((v + 139) as u8);
    } else if (108..=1131).contains(&v) {
        let a = v - 108;
        o.extend_from_slice(&[(a / 256 + 247) as u8, (a % 256) as u8]);
    } else if (-1131..=-108).contains(&v) {
        let a = -v - 108;
        o.extend_from_slice(&[(a / 256 + 251) as u8, (a % 256) as u8]);
    } else if i16::try_from(v).is_ok() {
        o.push(28);
        pi16(o, v as i16);
    } else {
        o.push(29);
        pi32(o, v);
    }
}

pub fn cs_int(o: &mut Vec<u8>, v: i32) {
    assert!(i16::try_from(v).is_ok());
    cff_dict_int(o, v);
}

pub fn cff_index(items: &[&[u8]], cff2: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if cff2 {
        pu32(&mut out, items.len() as u32);
    } else {
        pu16(&mut out, items.len() as u16);
    }
    if items.is_empty() {
        return out;
    }
    out.push(4);
    let mut off = 1u32;
    pu32(&mut out, off);
    for it in items {
        off += it.len() as u32;
        pu32(&mut out, off);
    }
    for it in items {
        out.extend_from_slice(it);
    }
    out
}

pub fn emit_dict_i32(o: &mut Vec<u8>, v: i32) {
    o.push(29);
    pi32(o, v);
}

pub fn cov1(gids: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, gids.len() as u16);
    for &g in gids {
        pu16(&mut o, g);
    }
    o
}

pub fn cov2(ranges: &[(u16, u16, u16)]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 2);
    pu16(&mut o, ranges.len() as u16);
    for &(s, e, idx) in ranges {
        for v in [s, e, idx] {
            pu16(&mut o, v);
        }
    }
    o
}

pub fn classdef1(start: u16, classes: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, start);
    pu16(&mut o, classes.len() as u16);
    for &c in classes {
        pu16(&mut o, c);
    }
    o
}

pub fn build_lookup(ltype: u16, flag: u16, mfs: Option<u16>, subs: &[&[u8]]) -> Vec<u8> {
    let hdr = 6 + subs.len() * 2 + if mfs.is_some() { 2 } else { 0 };
    let mut o = Vec::new();
    for v in [ltype, flag, subs.len() as u16] {
        pu16(&mut o, v);
    }
    let mut off = hdr;
    for s in subs {
        pu16(&mut o, off as u16);
        off += s.len();
    }
    if let Some(m) = mfs {
        pu16(&mut o, m);
    }
    for s in subs {
        o.extend_from_slice(s);
    }
    o
}

pub fn build_ext(inner_type: u16, inner: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, inner_type);
    pu32(&mut o, 8);
    o.extend_from_slice(inner);
    o
}

pub fn build_layout(features: &[(Tag, &[u16])], lookups: &[Vec<u8>], feat_vars: Option<&[u8]>) -> Vec<u8> {
    let mut sl = Vec::new();
    pu16(&mut sl, 1);
    sl.extend_from_slice(b"DFLT");
    for v in [8u16, 4, 0, 0, 0xFFFF, features.len() as u16] {
        pu16(&mut sl, v);
    }
    for i in 0..features.len() {
        pu16(&mut sl, i as u16);
    }
    let mut fl = Vec::new();
    pu16(&mut fl, features.len() as u16);
    let mut f_off = 2 + features.len() * 6;
    for (tag, lidxs) in features {
        fl.extend_from_slice(&tag.to_bytes());
        pu16(&mut fl, f_off as u16);
        f_off += 4 + lidxs.len() * 2;
    }
    for (_, lidxs) in features {
        pu16(&mut fl, 0);
        pu16(&mut fl, lidxs.len() as u16);
        for &li in *lidxs {
            pu16(&mut fl, li);
        }
    }
    let mut ll = Vec::new();
    pu16(&mut ll, lookups.len() as u16);
    let mut l_off = 2 + lookups.len() * 2;
    for l in lookups {
        pu16(&mut ll, l_off as u16);
        l_off += l.len();
    }
    for l in lookups {
        ll.extend_from_slice(l);
    }
    let hdr_len = if feat_vars.is_some() { 14 } else { 10 };
    let mut out = Vec::new();
    pu16(&mut out, 1);
    pu16(&mut out, u16::from(feat_vars.is_some()));
    pu16(&mut out, hdr_len as u16);
    pu16(&mut out, (hdr_len + sl.len()) as u16);
    pu16(&mut out, (hdr_len + sl.len() + fl.len()) as u16);
    if feat_vars.is_some() {
        pu32(&mut out, (hdr_len + sl.len() + fl.len() + ll.len()) as u32);
    }
    out.extend_from_slice(&sl);
    out.extend_from_slice(&fl);
    out.extend_from_slice(&ll);
    if let Some(fv) = feat_vars {
        out.extend_from_slice(fv);
    }
    out
}

pub fn gsub_single2(from: &[u16], to: &[u16]) -> Vec<u8> {
    let c = cov1(from);
    let mut o = Vec::new();
    pu16(&mut o, 2);
    pu16(&mut o, (6 + to.len() * 2) as u16);
    pu16(&mut o, to.len() as u16);
    for &g in to {
        pu16(&mut o, g);
    }
    o.extend_from_slice(&c);
    o
}

pub fn gsub_multiple(from: u16, to: &[u16]) -> Vec<u8> {
    let c = cov1(&[from]);
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, 8);
    pu16(&mut o, 1);
    pu16(&mut o, (8 + c.len()) as u16);
    o.extend_from_slice(&c);
    pu16(&mut o, to.len() as u16);
    for &g in to {
        pu16(&mut o, g);
    }
    o
}

pub fn anchor1(x: i16, y: i16) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pi16(&mut o, x);
    pi16(&mut o, y);
    o
}