//! Bounded number, transform and attribute parsing, and the iterative XML tag scanner.

use super::*;

pub(super) fn parse_transform_bounded(raw: &str) -> Option<Transform> {
    let mut m = Transform::IDENTITY;
    let mut ops = 0usize;
    let mut rest = raw.trim();
    while !rest.is_empty() {
        ops += 1;
        if ops > MAX_TRANSFORM_OPS {
            return None;
        }
        let (name, after) = rest.split_once('(')?;
        let (args, tail) = after.split_once(')')?;
        let op = name.trim().trim_start_matches(',').trim();
        let nums = parse_small_numbers::<6>(args)?;
        let t = match op {
            "matrix" if nums.len() == 6 => Transform::new(
                nums[0].clamp(-MAX_SCALE, MAX_SCALE),
                nums[1].clamp(-MAX_SCALE, MAX_SCALE),
                nums[2].clamp(-MAX_SCALE, MAX_SCALE),
                nums[3].clamp(-MAX_SCALE, MAX_SCALE),
                nums[4].clamp(-MAX_COORD, MAX_COORD),
                nums[5].clamp(-MAX_COORD, MAX_COORD),
            ),
            "translate" if matches!(nums.len(), 1 | 2) => Transform::translation(
                nums[0].clamp(-MAX_COORD, MAX_COORD),
                nums.get(1).copied().unwrap_or(0.0).clamp(-MAX_COORD, MAX_COORD),
            ),
            "scale" if matches!(nums.len(), 1 | 2) => {
                let sx = nums[0].clamp(-MAX_SCALE, MAX_SCALE);
                let sy = nums.get(1).copied().unwrap_or(sx).clamp(-MAX_SCALE, MAX_SCALE);
                Transform::scale(sx, sy)
            }
            "rotate" if matches!(nums.len(), 1 | 3) => {
                let deg = nums[0].clamp(-36_000.0, 36_000.0);
                let cx = nums.get(1).copied().unwrap_or(0.0).clamp(-MAX_COORD, MAX_COORD);
                let cy = nums.get(2).copied().unwrap_or(0.0).clamp(-MAX_COORD, MAX_COORD);
                rotate_transform(deg, cx, cy)
            }
            "skewX" if nums.len() == 1 => {
                Transform::new(1.0, 0.0, nums[0].clamp(-MAX_SKEW_DEG, MAX_SKEW_DEG).to_radians().tan(), 1.0, 0.0, 0.0)
            }
            "skewY" if nums.len() == 1 => {
                Transform::new(1.0, nums[0].clamp(-MAX_SKEW_DEG, MAX_SKEW_DEG).to_radians().tan(), 0.0, 1.0, 0.0, 0.0)
            }
            _ => return None,
        };
        m = super::super::super::then(t, m);
        if !super::super::local_ctm_is_safe(m) {
            return None;
        }
        rest = tail.trim().trim_start_matches(',').trim();
    }
    Some(m)
}

pub(in crate::icon::anim) fn rotate_transform(deg: f32, cx: f32, cy: f32) -> Transform {
    let (sin, cos) = (deg as f64).to_radians().sin_cos();
    let (cx, cy) = (cx as f64, cy as f64);
    let (tx, ty) = (cx - cos * cx + sin * cy, cy - sin * cx - cos * cy);
    Transform::new(cos as f32, sin as f32, -sin as f32, cos as f32, tx as f32, ty as f32)
}

/// Parses up to `N` finite floats directly onto the stack — zero heap allocation before caps.
pub(super) fn parse_small_numbers<const N: usize>(s: &str) -> Option<SmallVec<N>> {
    let mut out = SmallVec::<N>::new();
    let mut start: Option<usize> = None;
    let bytes = s.as_bytes();
    let mut prev = b' ';
    for (i, &b) in bytes.iter().enumerate() {
        let sign_split = (b == b'-' || b == b'+') && !matches!(prev, b'e' | b'E');
        let sep = b == b',' || b.is_ascii_whitespace();
        if (sep || (sign_split && start.is_some())) && let Some(st) = start.take() {
            if out.len == N {
                return None;
            }
            out.push(parse_finite(&s[st..i])?);
        }
        if !sep && start.is_none() {
            start = Some(i);
        }
        prev = b;
    }
    if let Some(st) = start {
        if out.len == N {
            return None;
        }
        out.push(parse_finite(&s[st..])?);
    }
    Some(out)
}

pub(super) struct SmallVec<const N: usize> {
    data: [f32; N],
    len: usize,
}

impl<const N: usize> SmallVec<N> {
    fn new() -> Self {
        Self { data: [0.0; N], len: 0 }
    }
    fn push(&mut self, v: f32) {
        self.data[self.len] = v;
        self.len += 1;
    }
    fn as_slice(&self) -> &[f32] {
        &self.data[..self.len]
    }
}

impl<const N: usize> std::ops::Deref for SmallVec<N> {
    type Target = [f32];
    fn deref(&self) -> &[f32] {
        self.as_slice()
    }
}

pub(super) fn parse_bounded_numbers(s: &str, max: usize) -> Option<Vec<f32>> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let bytes = s.as_bytes();
    let mut prev = b' ';
    for (i, &b) in bytes.iter().enumerate() {
        let sign_split = (b == b'-' || b == b'+') && !matches!(prev, b'e' | b'E');
        let sep = b == b',' || b.is_ascii_whitespace();
        if (sep || (sign_split && start.is_some())) && let Some(st) = start.take() {
            if out.len() >= max {
                return None;
            }
            out.push(parse_finite(&s[st..i])?);
        }
        if !sep && start.is_none() {
            start = Some(i);
        }
        prev = b;
    }
    if let Some(st) = start {
        if out.len() >= max {
            return None;
        }
        out.push(parse_finite(&s[st..])?);
    }
    Some(out)
}

pub(super) fn parse_finite(s: &str) -> Option<f32> {
    let v = s.trim().parse::<f32>().ok()?;
    v.is_finite().then_some(v)
}

pub(super) fn parse_dim(s: &str) -> Option<f32> {
    parse_finite(s.trim().trim_end_matches("px"))
}

pub(super) fn parse_opacity_opt(s: &str) -> Option<f32> {
    let t = s.trim();
    let v = match t.strip_suffix('%') {
        Some(p) => parse_finite(p)? / 100.0,
        None => parse_finite(t)?,
    };
    Some(v.clamp(0.0, 1.0))
}

pub(super) fn find_attr<'a>(attrs: &[(&'a str, &'a str)], name: &str) -> Option<&'a str> {
    attrs.iter().find(|&&(k, _)| k == name).map(|&(_, v)| v)
}

pub(super) enum Tok<'a> {
    Open { tag: &'a str, attrs: Vec<(&'a str, &'a str)>, self_closing: bool },
    Close(&'a str),
}

/// Iterative XML tag scanner supporting XML comments (including `>` inside comments), both single
/// and double quoted attribute values (including `>` inside attributes), and rejecting DTD/CDATA.
pub(super) struct XmlScanner<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> XmlScanner<'a> {
    pub(super) fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    pub(super) fn next_token(&mut self) -> Option<Option<Tok<'a>>> {
        let bytes = self.src.as_bytes();
        loop {
            let Some(rel) = self.src[self.pos..].find('<') else {
                return Some(None);
            };
            self.pos += rel;
            let rem = &self.src[self.pos..];
            if let Some(after) = rem.strip_prefix("<!--") {
                let end = after.find("-->")?;
                self.pos += 4 + end + 3;
                continue;
            }
            if rem.starts_with("<!") {
                // Reject DTD / CDATA / entity declarations.
                return None;
            }
            if let Some(after) = rem.strip_prefix("<?") {
                let end = after.find("?>")?;
                self.pos += 2 + end + 2;
                continue;
            }
            if rem.starts_with("</") {
                let close = rem.find('>')?;
                let tag = rem[2..close].trim();
                if tag.is_empty() {
                    return None;
                }
                self.pos += close + 1;
                return Some(Some(Tok::Close(tag)));
            }
            let mut i = self.pos + 1;
            let tag_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
                i += 1;
            }
            if i == tag_start {
                return None;
            }
            let tag = &self.src[tag_start..i];
            let mut attrs = Vec::new();
            loop {
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= bytes.len() {
                    return None;
                }
                if bytes[i] == b'>' {
                    self.pos = i + 1;
                    return Some(Some(Tok::Open { tag, attrs, self_closing: false }));
                }
                if bytes[i] == b'/' {
                    if bytes.get(i + 1) != Some(&b'>') {
                        return None;
                    }
                    self.pos = i + 2;
                    return Some(Some(Tok::Open { tag, attrs, self_closing: true }));
                }
                let attr_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'>' && bytes[i] != b'/' {
                    i += 1;
                }
                let attr_name = &self.src[attr_start..i];
                if attr_name.is_empty() {
                    return None;
                }
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if bytes.get(i) != Some(&b'=') {
                    return None;
                }
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let &quote = bytes.get(i).filter(|&&b| b == b'"' || b == b'\'')?;
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                if i >= bytes.len() {
                    return None;
                }
                let attr_val = &self.src[val_start..i];
                i += 1;
                if attrs.len() >= MAX_ATTRS_PER_TAG {
                    return None;
                }
                attrs.push((attr_name, attr_val));
            }
        }
    }
}
