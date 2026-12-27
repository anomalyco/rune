//! Zero-allocation CSS Fonts Level 4 § 5.2 face matching (`width` → `style` → `weight`, including
//! variable `wdth` and `wght` axis range containment) and variation / faux-bold / faux-oblique
//! synthesis.

use std::cmp::Ordering;
use std::ops::ControlFlow;

use super::FaceInfo;
use crate::fonts::locale::{Attributes, FontStyle, FontWeight, FontWidth, Synthesis};

const DEFAULT_OBLIQUE_ANGLE: f32 = 14.0;
const STACK_CAP: usize = 16;

#[inline]
pub fn sanitize_width_ratio(ratio: f32) -> f32 {
    if ratio.is_finite() && ratio > 0.0 { ratio.clamp(0.01, 100.0) } else { FontWidth::NORMAL.ratio() }
}

#[inline]
pub fn sanitize_weight_value(weight: f32) -> f32 {
    if weight.is_finite() { weight.clamp(1.0, 1000.0) } else { FontWeight::NORMAL.value() }
}

/// Normalizes requested matching attributes to finite, CSS Fonts 4-bounded values.
#[inline]
pub fn sanitize_attributes(attrs: Attributes) -> Attributes {
    let style = match attrs.style {
        FontStyle::Oblique(angle) => FontStyle::Oblique(
            angle.filter(|d| d.is_finite()).map(|d| if d == 0.0 { 0.0 } else { d.clamp(-90.0, 90.0) }),
        ),
        other => other,
    };
    Attributes {
        width: FontWidth::from_ratio(sanitize_width_ratio(attrs.width.ratio())),
        style,
        weight: FontWeight::new(sanitize_weight_value(attrs.weight.value())),
    }
}

#[inline]
fn sanitized_range((lo, hi): (f32, f32), fallback: f32, min: f32, max: f32, positive: bool) -> (f32, f32) {
    let a = if lo.is_finite() && (!positive || lo > 0.0) { lo.clamp(min, max) } else { fallback };
    let b = if hi.is_finite() && (!positive || hi > 0.0) { hi.clamp(min, max) } else { fallback };
    (a.min(b), a.max(b))
}

#[inline]
fn sanitized_bucket(f: &FaceInfo) -> ((f32, f32), FontStyle, (f32, f32)) {
    let w = sanitized_range(f.width_range(), sanitize_width_ratio(f.width().ratio()), 0.01, 100.0, true);
    let wt = sanitized_range(f.weight_range(), sanitize_weight_value(f.weight().value()), 1.0, 1000.0, false);
    (w, f.style(), wt)
}

#[derive(Clone, Copy)]
struct Candidate {
    index: usize,
    width_min: i32,
    width_max: i32,
    style: FontStyle,
    weight_min: f32,
    weight_max: f32,
    has_slnt: bool,
}

impl Candidate {
    #[inline]
    fn contains_width(self, width: i32) -> bool {
        self.width_min <= width && width <= self.width_max
    }

    #[inline]
    fn contains_weight(self, weight: f32) -> bool {
        self.weight_min <= weight && weight <= self.weight_max
    }
}

enum CandidateBuf {
    Stack { items: [Candidate; STACK_CAP], len: usize },
    Heap(Vec<Candidate>),
}

impl CandidateBuf {
    fn from_faces(faces: &[FaceInfo]) -> Self {
        let make = |(i, f): (usize, &FaceInfo)| {
            let ((w_min, w_max), style, (wt_min, wt_max)) = sanitized_bucket(f);
            Candidate {
                index: i,
                width_min: (w_min * 100.0).round() as i32,
                width_max: (w_max * 100.0).round() as i32,
                style,
                weight_min: wt_min,
                weight_max: wt_max,
                has_slnt: f.has_slant_axis(),
            }
        };
        if faces.len() <= STACK_CAP {
            let mut items = [Candidate {
                index: 0,
                width_min: 100,
                width_max: 100,
                style: FontStyle::Normal,
                weight_min: 400.0,
                weight_max: 400.0,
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

#[inline]
fn cmp_f32(a: f32, b: f32) -> Ordering {
    a.total_cmp(&b)
}

/// Retains candidates matching the CSS Fonts 4 § 5.2 winning width (range containment = distance
/// `0`, otherwise nearest endpoint in the spec-mandated search direction).
fn retain_best_width(set: &mut CandidateBuf, width: i32) {
    if set.as_slice().iter().any(|f| f.contains_width(width)) {
        set.retain(|f| f.contains_width(width));
        return;
    }
    let slice = set.as_slice();
    let target = if width <= 100 {
        slice
            .iter()
            .filter(|f| f.width_max < width)
            .map(|f| f.width_max)
            .max()
            .or_else(|| slice.iter().filter(|f| f.width_min > width).map(|f| f.width_min).min())
    } else {
        slice
            .iter()
            .filter(|f| f.width_min > width)
            .map(|f| f.width_min)
            .min()
            .or_else(|| slice.iter().filter(|f| f.width_max < width).map(|f| f.width_max).max())
    };
    let use_width = target.unwrap_or(slice[0].width_min);
    set.retain(|f| {
        if use_width < width {
            f.width_max == use_width
        } else {
            f.width_min == use_width
        }
    });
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
    if let Some(f) = set.iter().find(|f| f.contains_weight(weight)) {
        return Some(f.index);
    }
    if (400.0..=500.0).contains(&weight) {
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight_min >= weight && f.weight_min <= 500.0)
            .min_by(|x, y| cmp_f32(x.weight_min, y.weight_min))
        {
            return Some(f.index);
        }
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight_max < weight)
            .max_by(|x, y| cmp_f32(x.weight_max, y.weight_max))
        {
            return Some(f.index);
        }
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight_min > 500.0)
            .min_by(|x, y| cmp_f32(x.weight_min, y.weight_min))
        {
            return Some(f.index);
        }
    } else if weight < 400.0 {
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight_max <= weight)
            .max_by(|x, y| cmp_f32(x.weight_max, y.weight_max))
        {
            return Some(f.index);
        }
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight_min > weight)
            .min_by(|x, y| cmp_f32(x.weight_min, y.weight_min))
        {
            return Some(f.index);
        }
    } else {
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight_min >= weight)
            .min_by(|x, y| cmp_f32(x.weight_min, y.weight_min))
        {
            return Some(f.index);
        }
        if let Some(f) = set
            .iter()
            .filter(|f| f.weight_max < weight)
            .max_by(|x, y| cmp_f32(x.weight_max, y.weight_max))
        {
            return Some(f.index);
        }
    }
    None
}

/// Selects the best face index in `faces` for `attrs` per CSS Fonts Level 4 § 5.2.
pub fn match_face(
    faces: &[FaceInfo],
    attrs: Attributes,
    synthesize_style: bool,
) -> Option<usize> {
    let attrs = sanitize_attributes(attrs);
    match faces.len() {
        0 => return None,
        1 => return Some(0),
        _ => {}
    }
    let mut set = CandidateBuf::from_faces(faces);
    let width = (attrs.width.ratio() * 100.0).round() as i32;
    retain_best_width(&mut set, width);
    if let Some(use_style) = select_style(set.as_slice(), attrs.style, synthesize_style) {
        set.retain(|f| f.style == use_style);
    }
    select_weight(set.as_slice(), attrs.weight.value())
}

/// Visits every face in `faces` matching the winning `(width_range, style, weight_range)` bucket
/// in registration order (preserving multi-subset faces such as split icon fonts), then lazily
/// visits the `Attributes::default()` fallback face only if `visit` never returned `Break`,
/// `attrs != Attributes::default()`, and the default face lies outside the winning bucket.
pub fn visit_matching_faces<B>(
    faces: &[FaceInfo],
    attrs: Attributes,
    synthesize_style: bool,
    mut visit: impl FnMut(&FaceInfo) -> ControlFlow<B>,
) -> ControlFlow<B> {
    let attrs = sanitize_attributes(attrs);
    match faces.len() {
        0 => return ControlFlow::Continue(()),
        1 => return visit(&faces[0]),
        _ => {}
    }
    let winning_bucket = if let Some(best_idx) = match_face(faces, attrs, synthesize_style) {
        let bucket = sanitized_bucket(&faces[best_idx]);
        for face in faces {
            if sanitized_bucket(face) == bucket {
                visit(face)?;
            }
        }
        Some(bucket)
    } else {
        None
    };
    let has_ranged = faces.iter().any(FaceInfo::has_unicode_ranges);
    let default_attrs = Attributes::default();
    let mut visited_default_bucket = None;
    if (winning_bucket.is_none() || attrs != default_attrs)
        && let Some(def_idx) = match_face(faces, default_attrs, synthesize_style)
    {
        let def = &faces[def_idx];
        let def_bucket = sanitized_bucket(def);
        if winning_bucket != Some(def_bucket) {
            if has_ranged {
                for face in faces {
                    if sanitized_bucket(face) == def_bucket {
                        visit(face)?;
                    }
                }
            } else {
                visit(def)?;
            }
            visited_default_bucket = Some(def_bucket);
        }
    }
    // When a family splits scripts across `unicode-range` faces that differ in weight/axis range
    // (for example a variable Latin face paired with a static Greek face), also offer remaining
    // buckets so code points outside the winning bucket's ranges stay inside the same family.
    if has_ranged {
        for face in faces {
            let b = sanitized_bucket(face);
            if winning_bucket != Some(b) && visited_default_bucket != Some(b) {
                visit(face)?;
            }
        }
    }
    ControlFlow::Continue(())
}

/// Computes variable-axis settings and faux bold/oblique synthesis for `face` against `attrs`.
pub fn compute_synthesis(face: &FaceInfo, attrs: Attributes) -> Synthesis {
    let attrs = sanitize_attributes(attrs);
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
                        synth.vars[len] = (*b"slnt", -DEFAULT_OBLIQUE_ANGLE);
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
                        synth.vars[len] = (*b"slnt", if degrees == 0.0 { 0.0 } else { -degrees });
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