//! Zero-allocation CSS Fonts Level 4 § 5.2 face matching (`width` → `style` → `weight`) and
//! variation / faux-bold / faux-oblique synthesis.

use std::cmp::Ordering;

use super::FaceInfo;
use crate::fonts::locale::{Attributes, FontStyle, Synthesis};

const DEFAULT_OBLIQUE_ANGLE: f32 = 14.0;
const STACK_CAP: usize = 16;

#[derive(Clone, Copy)]
struct Candidate {
    index: usize,
    width: i32,
    style: FontStyle,
    weight: f32,
    has_slnt: bool,
}

enum CandidateBuf {
    Stack { items: [Candidate; STACK_CAP], len: usize },
    Heap(Vec<Candidate>),
}

impl CandidateBuf {
    fn from_faces(faces: &[FaceInfo]) -> Self {
        let make = |(i, f): (usize, &FaceInfo)| Candidate {
            index: i,
            width: (f.width().ratio() * 100.0) as i32,
            style: f.style(),
            weight: f.weight().value(),
            has_slnt: f.has_slant_axis(),
        };
        if faces.len() <= STACK_CAP {
            let mut items = [Candidate {
                index: 0,
                width: 100,
                style: FontStyle::Normal,
                weight: 400.0,
                has_slnt: false,
            }; STACK_CAP];
            for (dst, cand) in items.iter_mut().zip(faces.iter().enumerate().map(make)) {
                *dst = cand;
            }
            Self::Stack { items, len: faces.len() }
        } else {
            Self::Heap(faces.iter().enumerate().map(make).collect())
        }
    }

    #[inline]
    fn as_slice(&self) -> &[Candidate] {
        match self {
            Self::Stack { items, len } => &items[..*len],
            Self::Heap(vec) => vec.as_slice(),
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&Candidate) -> bool) {
        match self {
            Self::Stack { items, len } => {
                let mut write = 0usize;
                for read in 0..*len {
                    if keep(&items[read]) {
                        items[write] = items[read];
                        write += 1;
                    }
                }
                *len = write;
            }
            Self::Heap(vec) => vec.retain(keep),
        }
    }
}

#[inline]
fn oblique_angle(style: FontStyle) -> Option<f32> {
    match style {
        FontStyle::Oblique(angle) => Some(angle.unwrap_or(DEFAULT_OBLIQUE_ANGLE)),
        _ => None,
    }
}

#[inline]
fn oblique_style(style: FontStyle) -> Option<(FontStyle, f32)> {
    match style {
        FontStyle::Oblique(angle) => Some((style, angle.unwrap_or(DEFAULT_OBLIQUE_ANGLE))),
        _ => None,
    }
}

fn cmp_f32(a: f32, b: f32) -> Ordering {
    a.partial_cmp(&b).unwrap_or(Ordering::Less)
}

fn select_width(set: &[Candidate], width: i32) -> i32 {
    if set.iter().any(|f| f.width == width) {
        return width;
    }
    if width <= 100 {
        if let Some(found) = set.iter().filter(|f| f.width < width).max_by_key(|f| f.width) {
            return found.width;
        }
        if let Some(found) = set.iter().filter(|f| f.width > width).min_by_key(|f| f.width) {
            return found.width;
        }
    } else {
        if let Some(found) = set.iter().filter(|f| f.width > width).min_by_key(|f| f.width) {
            return found.width;
        }
        if let Some(found) = set.iter().filter(|f| f.width < width).max_by_key(|f| f.width) {
            return found.width;
        }
    }
    set[0].width
}

fn select_oblique_fallback(
    set: &[Candidate],
    positive_branch: bool,
    synthesize_style: bool,
) -> Option<FontStyle> {
    if synthesize_style {
        if set.iter().any(|f| f.has_slnt) {
            return None;
        }
        return Some(if set.iter().any(|f| f.style == FontStyle::Normal) {
            FontStyle::Normal
        } else {
            set[0].style
        });
    }
    if set.iter().any(|f| f.style == FontStyle::Italic) {
        return Some(FontStyle::Italic);
    }
    let obliques = set.iter().filter_map(|f| oblique_style(f.style));
    let found = if positive_branch {
        obliques
            .filter(|(_, a)| *a <= 0.0)
            .max_by(|x, y| cmp_f32(x.1, y.1))
    } else {
        obliques
            .filter(|(_, a)| *a >= 0.0)
            .min_by(|x, y| cmp_f32(x.1, y.1))
    };
    Some(found.map_or(set[0].style, |(s, _)| s))
}

fn select_style(set: &[Candidate], style: FontStyle, synthesize_style: bool) -> Option<FontStyle> {
    if set.iter().any(|f| f.style == style) {
        return Some(style);
    }
    let obliques = set.iter().filter_map(|f| oblique_style(f.style));
    if style == FontStyle::Italic {
        if let Some((s, _)) = obliques
            .clone()
            .filter(|(_, a)| *a >= DEFAULT_OBLIQUE_ANGLE)
            .min_by(|x, y| cmp_f32(x.1, y.1))
        {
            return Some(s);
        }
        if let Some((s, _)) = obliques
            .clone()
            .filter(|(_, a)| *a > 0.0 && *a < DEFAULT_OBLIQUE_ANGLE)
            .max_by(|x, y| cmp_f32(x.1, y.1))
        {
            return Some(s);
        }
        if let Some((s, _)) = obliques
            .filter(|(_, a)| *a < 0.0)
            .max_by(|x, y| cmp_f32(x.1, y.1))
        {
            return Some(s);
        }
        return Some(set[0].style);
    }
    if let Some(angle) = oblique_angle(style) {
        if angle >= DEFAULT_OBLIQUE_ANGLE {
            if let Some((s, _)) = obliques
                .clone()
                .filter(|(_, a)| *a >= angle)
                .min_by(|x, y| cmp_f32(x.1, y.1))
            {
                return Some(s);
            }
            if let Some((s, _)) = obliques
                .filter(|(_, a)| *a > 0.0 && *a < angle)
                .max_by(|x, y| cmp_f32(x.1, y.1))
            {
                return Some(s);
            }
            return select_oblique_fallback(set, true, synthesize_style);
        }
        if angle >= 0.0 {
            if let Some((s, _)) = obliques
                .clone()
                .filter(|(_, a)| *a > 0.0 && *a < angle)
                .max_by(|x, y| cmp_f32(x.1, y.1))
            {
                return Some(s);
            }
            if let Some((s, _)) = obliques
                .filter(|(_, a)| *a >= angle)
                .min_by(|x, y| cmp_f32(x.1, y.1))
            {
                return Some(s);
            }
            return select_oblique_fallback(set, true, synthesize_style);
        }
        if angle > -DEFAULT_OBLIQUE_ANGLE {
            if let Some((s, _)) = obliques
                .clone()
                .filter(|(_, a)| *a < 0.0 && *a > angle)
                .min_by(|x, y| cmp_f32(x.1, y.1))
            {
                return Some(s);
            }
            if let Some((s, _)) = obliques
                .filter(|(_, a)| *a <= angle)
                .max_by(|x, y| cmp_f32(x.1, y.1))
            {
                return Some(s);
            }
            return select_oblique_fallback(set, false, synthesize_style);
        }
        if let Some((s, _)) = obliques
            .clone()
            .filter(|(_, a)| *a <= angle)
            .max_by(|x, y| cmp_f32(x.1, y.1))
        {
            return Some(s);
        }
        if let Some((s, _)) = obliques
            .filter(|(_, a)| *a < 0.0 && *a > angle)
            .min_by(|x, y| cmp_f32(x.1, y.1))
        {
            return Some(s);
        }
        return select_oblique_fallback(set, false, synthesize_style);
    }
    // Requested style is Normal.
    if let Some((s, _)) = obliques
        .clone()
        .filter(|(_, a)| *a >= 0.0)
        .min_by(|x, y| cmp_f32(x.1, y.1))
    {
        return Some(s);
    }
    if set.iter().any(|f| f.style == FontStyle::Italic) {
        return Some(FontStyle::Italic);
    }
    if let Some((s, _)) = obliques
        .filter(|(_, a)| *a < 0.0)
        .max_by(|x, y| cmp_f32(x.1, y.1))
    {
        return Some(s);
    }
    Some(set[0].style)
}

fn select_weight(set: &[Candidate], weight: f32) -> Option<usize> {
    if let Some(f) = set.iter().find(|f| f.weight == weight) {
        return Some(f.index);
    }
    if (400.0..=500.0).contains(&weight) {
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight >= weight && f.weight <= 500.0)
            .min_by(|x, y| cmp_f32(x.weight, y.weight))
        {
            return Some(f.index);
        }
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight < weight)
            .max_by(|x, y| cmp_f32(x.weight, y.weight))
        {
            return Some(f.index);
        }
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight > 500.0)
            .min_by(|x, y| cmp_f32(x.weight, y.weight))
        {
            return Some(f.index);
        }
    } else if weight < 400.0 {
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight <= weight)
            .max_by(|x, y| cmp_f32(x.weight, y.weight))
        {
            return Some(f.index);
        }
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight > weight)
            .min_by(|x, y| cmp_f32(x.weight, y.weight))
        {
            return Some(f.index);
        }
    } else {
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight >= weight)
            .min_by(|x, y| cmp_f32(x.weight, y.weight))
        {
            return Some(f.index);
        }
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight < weight)
            .max_by(|x, y| cmp_f32(x.weight, y.weight))
        {
            return Some(f.index);
        }
    }
    None
}

/// Selects the best face index in `faces` for `attrs` per CSS Fonts Level 4 § 5.2.
pub(crate) fn match_face(
    faces: &[FaceInfo],
    attrs: Attributes,
    synthesize_style: bool,
) -> Option<usize> {
    match faces.len() {
        0 => return None,
        1 => return Some(0),
        _ => {}
    }
    let mut set = CandidateBuf::from_faces(faces);
    let width = (attrs.width.ratio() * 100.0) as i32;
    let use_width = select_width(set.as_slice(), width);
    set.retain(|f| f.width == use_width);
    if let Some(use_style) = select_style(set.as_slice(), attrs.style, synthesize_style) {
        set.retain(|f| f.style == use_style);
    }
    select_weight(set.as_slice(), attrs.weight.value())
}

/// Iterates over every face index in `faces` matching the winning `(width, style, weight)`
/// attributes (preserving multi-subset faces such as split icon fonts).
pub(crate) fn match_faces(
    faces: &[FaceInfo],
    attrs: Attributes,
    synthesize_style: bool,
) -> impl Iterator<Item = usize> + '_ {
    let best = match_face(faces, attrs, synthesize_style).map(|idx| {
        let f = &faces[idx];
        (f.width(), f.style(), f.weight())
    });
    faces.iter().enumerate().filter_map(move |(idx, f)| {
        let (bw, bs, bwt) = best?;
        (f.width() == bw && f.style() == bs && f.weight() == bwt).then_some(idx)
    })
}

/// Computes variable-axis settings and faux bold/oblique synthesis for `face` against `attrs`.
pub(crate) fn compute_synthesis(face: &FaceInfo, attrs: Attributes) -> Synthesis {
    let mut synth = Synthesis::default();
    let mut len = 0usize;
    if face.has_width_axis() && face.width() != attrs.width {
        synth.vars[len] = (*b"wdth", attrs.width.percentage());
        len += 1;
    }
    if let Some(weight_axis) = face.axes().iter().find(|a| a.tag == *b"wght") {
        if weight_axis.default != attrs.weight.value() {
            synth.vars[len] = (*b"wght", attrs.weight.value());
            len += 1;
        }
    } else if attrs.weight.value() > face.weight().value() + 200.0 {
        synth.embolden = true;
    }
    if face.style() != attrs.style {
        match attrs.style {
            FontStyle::Normal => {}
            FontStyle::Italic => {
                if face.style() == FontStyle::Normal {
                    if face.has_italic_axis() {
                        synth.vars[len] = (*b"ital", 1.0);
                        len += 1;
                    } else if face.has_slant_axis() {
                        synth.vars[len] = (*b"slnt", DEFAULT_OBLIQUE_ANGLE);
                        len += 1;
                    } else {
                        synth.skew = DEFAULT_OBLIQUE_ANGLE as i8;
                    }
                }
            }
            FontStyle::Oblique(angle) => {
                if face.style() == FontStyle::Normal {
                    let degrees = angle.unwrap_or(DEFAULT_OBLIQUE_ANGLE);
                    if face.has_slant_axis() {
                        synth.vars[len] = (*b"slnt", degrees);
                        len += 1;
                    } else if face.has_italic_axis() && degrees > 0.0 {
                        synth.vars[len] = (*b"ital", 1.0);
                        len += 1;
                    } else {
                        synth.skew = degrees.clamp(-90.0, 90.0) as i8;
                    }
                }
            }
        }
    }
    synth.len = len as u8;
    synth
}