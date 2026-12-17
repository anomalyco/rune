//! A label whose numbers roll like Kit's rolling-number (`kitlangton/rolling-number`): each digit
//! place is a wheel of faces 0–9 behind a soft-edged slot, rolling the way the number moved on a
//! critically damped spring, while the columns around it slide to their new places.
//!
//! The label is split into tokens ([`tokens`]): each number's digits keyed by place around the
//! decimal point (so "5" → "15" keeps the ones wheel, "$9.9" → "$10.9" the tenths), its grouping
//! separators, decimal point, sign and currency, and the graphemes of the prose around it. On a
//! change ([`memory`]):
//!
//! - A digit that stays rolls through only the faces between its old and new place, up as the
//!   displayed number grows and down as it shrinks; one that doesn't change holds still. Every
//!   wheel rolls on rolling-number's spring, `x(t) = target + (d + (v + 10d)·t)·e^(−10t)` over
//!   the duration (500 ms by default), and a newer value retargets it from where it is, with its
//!   velocity. On a burst the reel skips unpainted laps and limits its cruising speed.
//! - Columns slide to their new x on the same spring and the label's width follows, so the text
//!   around it glides with it.
//! - A new digit slides out from where its neighbour was (`collapsePositions`), holds below its
//!   slot for the first 14 % while room opens, then rises and fades in. New glyphs cascade
//!   outward from the digits that stay, inside 30 % of the duration. A new grouping separator
//!   waits for that hold, then fades in quickly.
//! - A digit that goes fades out in place over 65 % of the duration, a symbol over 180 ms. A
//!   sign, currency or prose glyph that changes crossfades in place with a small scale.
//!
//! Text with right-to-left or bidi controls shows as one text, unanimated. Each label remembers
//! its last columns by its [`RollingText::new`] key (per thread, bounded); rebuilding with the
//! same text is a no-op.

#[path = "rolling_text/memory.rs"]
mod memory;
#[path = "rolling_text/tokens.rs"]
mod tokens;
#[path = "rolling_text/wheel.rs"]
mod wheel;

use rune::text::Run;
use rune::{Align, Anim, AnimExt, Color, Curve, Direction, Easing, Edge, El, Spring, SpringPair, TextStyle, Transition, el, row, text};

pub use wheel::Cascade;

use crate::Kit;
use memory::{Col, Opts};
use tokens::Kind;

#[inline]
fn finite_non_neg(value: f32) -> f32 {
    if value.is_finite() { value.max(0.0) } else { 0.0 }
}

/// A label whose numbers roll, digit by digit, like Kit's rolling-number.
///
/// ```
/// # use rune_kit_core::{Kit, RollingText};
/// # let k = Kit::neutral(true);
/// # let (tools, secs) = (12, 14);
/// # let _ = (
/// RollingText::new("tools", format!("Used {tools} tools")).font(k.ty.ui_medium).build(&k),
/// RollingText::new("secs", format!("{secs}s")).duration(0.36).trailing().build(&k),
/// # );
/// ```
pub struct RollingText {
    key: String,
    text: String,
    font: Option<TextStyle>,
    color: Option<Color>,
    spring: Spring,
    duration: f32,
    stagger: Option<f32>,
    cascade: Cascade,
    from: Edge,
    trailing: bool,
    blur: bool,
    reduced: bool,
    edge: Option<f32>,
}

impl RollingText {
    /// rolling-number's default duration, in seconds.
    pub const DURATION: f32 = 0.5;
    /// The roll and slide spring for [`Self::DURATION`]: critically damped at `ω = 10 / 0.5 s`,
    /// rolling-number's own curve. A row around the label slides with it on this spring.
    pub const SPRING: Spring = Spring::new(Self::DURATION * core::f32::consts::TAU / 10.0, 0.0);

    /// `key` names this label (it keys the row and remembers the previous text); `text` is what
    /// it shows now.
    #[inline]
    pub fn new(key: impl Into<String>, text: impl Into<String>) -> RollingText {
        RollingText::new_inner(key.into(), text.into())
    }

    fn new_inner(key: String, text: String) -> RollingText {
        RollingText {
            key,
            text,
            font: None,
            color: None,
            spring: Self::SPRING,
            duration: Self::DURATION,
            stagger: None,
            cascade: Cascade::Outward,
            from: Edge::Bottom,
            trailing: false,
            blur: false,
            reduced: false,
            edge: None,
        }
    }
    pub fn font(mut self, font: TextStyle) -> Self {
        self.font = Some(font);
        self
    }
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }
    /// How long a change takes, in seconds (default 0.5): the wheels' and columns' spring, and
    /// the entrance, fades and cascade scaled to it. 0.36 s suits small inline counters.
    pub fn duration(mut self, secs: f32) -> Self {
        let secs = if secs.is_finite() { secs.clamp(0.01, 10.0) } else { Self::DURATION };
        self.duration = secs;
        self.spring = wheel::spring(secs);
        self
    }
    /// The roll and slide spring (default [`RollingText::SPRING`]). The entrance, fades and
    /// cascade scale to the duration it stands for (its period × 10 / 2π).
    pub fn spring(mut self, spring: Spring) -> Self {
        if spring == Spring::NONE {
            self.spring = Spring::NONE;
            self.duration = 0.01;
        } else if let Some(valid) = Spring::try_new(spring.duration, spring.bounce) {
            self.spring = valid;
            self.duration = wheel::duration_of(valid).clamp(0.01, 10.0);
        } else {
            self.spring = Self::SPRING;
            self.duration = Self::DURATION;
        }
        self
    }
    /// The longest gap between one new glyph and the next in the cascade, in seconds (default
    /// 4.5 % of the duration). The whole cascade still fits in 30 % of the duration.
    pub fn stagger(mut self, secs: f32) -> Self {
        self.stagger = Some(if secs.is_finite() { secs.max(0.0) } else { 0.0 });
        self
    }
    /// The order new glyphs cascade in (default [`Cascade::Outward`]).
    pub fn cascade(mut self, cascade: Cascade) -> Self {
        self.cascade = cascade;
        self
    }
    /// The edge new digits rise from. Default `Edge::Bottom`: wheels roll up as the number
    /// grows. `Edge::Top` turns both around.
    pub fn from(mut self, edge: Edge) -> Self {
        self.from = edge;
        self
    }
    /// The number the label shows. Wheels roll the way the displayed number moved, as
    /// rolling-number's `direction: "auto"` does (by magnitude, so −5 → −6 rolls up like its
    /// digits), so the value only documents the call; kept so callers needn't change.
    pub fn value(self, _value: f64) -> Self {
        self
    }
    /// The label sits against its trailing edge (right-aligned), so it widens to the left. The
    /// label and its columns ride their parent's trailing edge ([`El::ride_trailing`]): "9s" →
    /// "10s" rolls the "0" in beside the "s" and the "1" in to its left, whatever spring the row
    /// around it slides on.
    pub fn trailing(mut self) -> Self {
        self.trailing = true;
        self
    }
    /// A faint vertical smear on fast rolls, as rolling-number's `motionBlur` (default off,
    /// razor sharp).
    pub fn motion_blur(mut self, on: bool) -> Self {
        self.blur = on;
        self
    }
    /// Land changes at once: wheels swap without rolling and nothing cascades or holds. Pass
    /// [`Cx::system_reduced_motion`](rune::Cx::system_reduced_motion); Rune already turns
    /// entrances into short fades under Reduce Motion.
    pub fn reduced_motion(mut self, on: bool) -> Self {
        self.reduced = on;
        self
    }
    /// Height in points of the top and bottom linear edge mask on each digit slot.
    /// Defaults to `0.12 em` with a `2.5 pt` floor (clamped clear of resting cap height).
    pub fn edge_fade(mut self, pt: f32) -> Self {
        self.edge = Some(finite_non_neg(pt));
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let font = self.font.unwrap_or(k.ty.ui);
        let color = self.color.unwrap_or(k.c.text_base);
        if tokens::bidi(&self.text) {
            return text(self.text).key(self.key).font(font).color(color);
        }
        let opts = Opts {
            duration: self.duration,
            stagger: self.stagger,
            cascade: self.cascade,
            trailing: self.trailing,
            flip: self.from == Edge::Top,
            reduced: self.reduced,
        };
        let plan = memory::plan(&self.key, &self.text, font, opts);
        let look = Look { font, color, h: font.line_px(), d: self.duration, rise: if opts.flip { -1.0 } else { 1.0 }, run: Run::new(self.text.as_str()), spring: self.spring, reduced: self.reduced, blur: self.blur, trailing: self.trailing, edge: self.edge };
        // Digits and Latin read left to right even in a right-to-left window, so 12 never reads 21.
        let mut e = row().key(self.key.as_str()).dir(Direction::Ltr).role("text").label(self.text).h(look.h).motion(self.spring);
        e = look.lead(e);
        if plan.kiss {
            // A replaced symbol leaves growing a little as its replacement settles in.
            e = e.child_exit(Transition::asymmetric(Transition::identity(), Transition::scale(1.04)).springs(SpringPair::new(look.quick(), look.quick())));
        }
        let mut key_buf = KeyBuf::new(&self.key);
        for c in plan.cols.iter() {
            key_buf.set_col(c.id);
            e = e.child(match &c.wheel {
                Some(w) => look.wheel(&mut key_buf, c, w),
                None => look.symbol(&mut key_buf, c),
            });
        }
        e
    }
}

/// Reusable key formatter for one [`RollingText`] build: formats `"{prefix}.{col_id}"`,
/// `"{col}.t"`, `"{col}.t.{face}"`, etc. in place on a stack buffer (falling back to a single
/// reused heap `String` only for prefixes > 64 bytes) so digit columns pay 0 `format!` allocs.
struct KeyBuf {
    stack: [u8; 128],
    heap: String,
    use_heap: bool,
    prefix_len: usize,
    col_len: usize,
}

impl KeyBuf {
    fn new(prefix: &str) -> Self {
        let mut stack = [0u8; 128];
        if prefix.len() <= 64 {
            stack[..prefix.len()].copy_from_slice(prefix.as_bytes());
            Self { stack, heap: String::new(), use_heap: false, prefix_len: prefix.len(), col_len: prefix.len() }
        } else {
            let mut heap = String::with_capacity(prefix.len() + 40);
            heap.push_str(prefix);
            Self { stack, heap, use_heap: true, prefix_len: prefix.len(), col_len: prefix.len() }
        }
    }

    fn set_col(&mut self, id: u64) {
        use std::fmt::Write as _;
        if self.use_heap {
            self.heap.truncate(self.prefix_len);
            write!(self.heap, ".{id}").ok();
            self.col_len = self.heap.len();
        } else {
            let mut pos = self.prefix_len;
            self.stack[pos] = b'.';
            pos += 1;
            pos += write_u64_ascii(&mut self.stack[pos..], id);
            self.col_len = pos;
        }
    }

    #[inline]
    fn col(&self) -> &str {
        if self.use_heap {
            &self.heap[..self.col_len]
        } else {
            std::str::from_utf8(&self.stack[..self.col_len]).expect("UTF-8 column key")
        }
    }

    #[inline]
    fn with_suffix(&mut self, suffix: &str) -> &str {
        if self.use_heap {
            self.heap.truncate(self.col_len);
            self.heap.push_str(suffix);
            self.heap.as_str()
        } else {
            let end = self.col_len + suffix.len();
            self.stack[self.col_len..end].copy_from_slice(suffix.as_bytes());
            std::str::from_utf8(&self.stack[..end]).expect("UTF-8 suffixed key")
        }
    }

    #[inline]
    fn with_suffix_face(&mut self, suffix: &str, face: i64) -> &str {
        use std::fmt::Write as _;
        if self.use_heap {
            self.heap.truncate(self.col_len);
            self.heap.push_str(suffix);
            write!(self.heap, ".{face}").ok();
            self.heap.as_str()
        } else {
            let mut pos = self.col_len;
            self.stack[pos..pos + suffix.len()].copy_from_slice(suffix.as_bytes());
            pos += suffix.len();
            self.stack[pos] = b'.';
            pos += 1;
            pos += write_i64_ascii(&mut self.stack[pos..], face);
            std::str::from_utf8(&self.stack[..pos]).expect("UTF-8 face key")
        }
    }
}

#[inline]
fn write_u64_ascii(dst: &mut [u8], mut n: u64) -> usize {
    let mut tmp = [0u8; 20];
    let mut i = tmp.len();
    loop {
        i -= 1;
        tmp[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let len = tmp.len() - i;
    dst[..len].copy_from_slice(&tmp[i..]);
    len
}

#[inline]
fn write_i64_ascii(dst: &mut [u8], n: i64) -> usize {
    if n < 0 {
        dst[0] = b'-';
        1 + write_u64_ascii(&mut dst[1..], n.unsigned_abs())
    } else {
        write_u64_ascii(dst, n as u64)
    }
}

/// How this build draws its columns.
struct Look {
    font: TextStyle,
    color: Color,
    h: f32,
    d: f32,
    rise: f32,
    run: Run,
    spring: Spring,
    reduced: bool,
    blur: bool,
    trailing: bool,
    edge: Option<f32>,
}

impl Look {
    /// rolling-number's short fade for symbols: `min(duration, 180 ms)`.
    fn quick(&self) -> Spring {
        wheel::spring(self.d.min(0.18))
    }

    /// A trailing label's columns ride its trailing edge; a leading one's lead with their width
    /// (`El::width_leads`), as a button or row sliding around the label does.
    fn lead(&self, e: El) -> El {
        if self.trailing { e.ride_trailing() } else { e.width_leads() }
    }

    /// The column's own entrance: sliding out from where its neighbour was.
    fn slide(&self, c: &Col) -> Transition {
        if c.enters && c.dx.abs() > 0.01 { Transition::offset(c.dx, 0.0) } else { Transition::identity() }
    }

    /// One strip of faces `lo..=hi` on `key_buf` with suffix `suffix`.
    fn build_reel(&self, key_buf: &mut KeyBuf, suffix: &str, w: &memory::Wheel, lo: i64, hi: i64, roll: Anim, dy: f32) -> El {
        let mut r = el()
            .key(key_buf.with_suffix(suffix))
            .absolute(0.0, 0.0)
            .w_full()
            .h(self.h)
            .frame_motion(Anim::INSTANT)
            .offset(0.0, -(w.target.saturating_sub(w.base) as f32) * self.h + dy)
            .offset_motion(roll)
            .pixel_snap_offset(false)
            .transition(Transition::identity());
        for p in lo..=hi {
            r = r.child(
                text(wheel::face_str(p))
                    .key(key_buf.with_suffix_face(suffix, p))
                    .font(self.font)
                    .color(self.color)
                    .absolute(0.0, p.saturating_sub(w.base) as f32 * self.h)
                    .w_full()
                    .align(Align::Center)
                    .transition(Transition::none())
                    .a11y_hidden(),
            );
        }
        r
    }

    /// A digit: a wheel of faces in a slot that clips and softens only its top and bottom (0.12
    /// em each), padded 0.15 em each side so an italic overhang is never cut.
    fn wheel(&self, key_buf: &mut KeyBuf, c: &Col, w: &memory::Wheel) -> El {
        let size = self.font.size;
        let side = size * 0.15;
        let clear = ((self.h - 0.73 * size) * 0.5 - 0.5).max(0.0);
        let fade = finite_non_neg(self.edge.unwrap_or_else(|| (size * 0.12).max(2.5).min(clear)));
        let fade = if self.h.is_finite() { fade.min((self.h * 0.5).max(0.0)) } else { fade };
        let (lo, hi) = w.span();
        let roll: Anim = if self.reduced { Anim::INSTANT } else { Anim::from(w.curve(self.spring)).delay(finite_non_neg(w.delay)) };
        // The reel moves by whole lines from its base; face `p` sits at line `p − base` of it
        // for the wheel's life, so faces come and go without anything moving, a face's baseline
        // is the same at rest and in flight, and the reel lands exactly.
        let mut sharp = self.build_reel(key_buf, ".t", w, lo, hi, roll, 0.0);
        // The slot takes the digit's slice of the label shaped as one line; the faces centre in it.
        let size_to = text(c.text.as_str()).key(key_buf.with_suffix(".w")).font(self.font).advance_in(&self.run, c.at).opacity(0.0).transition(Transition::identity()).a11y_hidden();
        let mut rise = el().key(key_buf.with_suffix(".r")).h(self.h).child(size_to);
        if let Some(track) = &w.track {
            rise = rise.drawn_rect_into(&track.slot);
            sharp = sharp.drawn_rect_into(&track.reel);
        }
        if self.blur && !self.reduced {
            let (fade, layer) = self.smear(key_buf, w, lo, hi, roll);
            // A sequence on the reel itself would hold its offset, so the fade sits around it.
            let mut wrap = el().key(key_buf.with_suffix(".k")).absolute(0.0, 0.0).w_full().h_full().transition(Transition::identity());
            if let Some(fade) = fade {
                wrap = wrap.sequence(fade);
            }
            rise = rise.child(wrap.child(sharp)).child(layer);
        } else {
            rise = rise.child(sharp);
        }
        if c.enters {
            rise = rise
                .transition(Transition::asymmetric(Transition::offset(0.0, self.rise * self.h), Transition::identity()))
                .transition_motion(Curve::tween(self.d, Easing::Piecewise(wheel::ENTRANCE.as_slice())), Anim::INSTANT)
                .enter_delay(finite_non_neg(c.delay));
        } else {
            rise = rise.transition(Transition::identity());
        }
        let enter = if c.enters { self.slide(c).combined(Transition::opacity()) } else { Transition::identity() };
        // Rune lets a child under an entering parent ride its entrance, so the rise sits under a
        // spacer that is simply there.
        let spacer = el().key(key_buf.with_suffix(".s")).h(self.h).transition(Transition::identity()).child(rise);
        let slot = el().key(key_buf.col())
            .h(self.h)
            .a11y_hidden()
            .px(side)
            .ml(-side)
            .mr(-side)
            .transition(Transition::asymmetric(enter, Transition::opacity()).springs(SpringPair::new(self.spring, wheel::spring(self.d * 0.65))))
            .child(spacer);
        let slot = if !self.reduced && fade > 0.0 {
            slot.clip_fade_linear(0.0, fade, 0.0, fade).clip_fade_while_moving()
        } else {
            slot.clip_soft(0.0)
        };
        self.lead(slot)
    }

    /// A sign, currency, separator, decimal point or prose glyph: it slides and crossfades over
    /// `min(duration, 180 ms)`, a replacement with a small scale.
    fn symbol(&self, key_buf: &mut KeyBuf, c: &Col) -> El {
        let quick = self.quick();
        // A new separator waits for the digit beside it to rise.
        let hold = if c.kind == Kind::Group && !c.replaces && !self.reduced { wheel::HOLD * self.d } else { 0.0 };
        let wait = finite_non_neg(finite_non_neg(c.delay) + finite_non_neg(hold));
        let fade = if c.replaces { Transition::scale(0.96) } else { Transition::opacity() };
        let mut glyph = text(c.text.as_str()).key(key_buf.with_suffix(".t")).font(self.font).color(self.color).advance_in(&self.run, c.at).transition(Transition::identity()).a11y_hidden();
        // The row reads the whole label; its columns are only drawing.
        let col = el().key(key_buf.col()).h(self.h).a11y_hidden();
        let col = if !c.enters {
            col.transition(Transition::asymmetric(Transition::identity(), Transition::opacity()).springs(SpringPair::new(quick, quick)))
        } else if c.dx.abs() <= 0.01 {
            col.transition(Transition::asymmetric(fade, Transition::opacity()).springs(SpringPair::new(quick, quick))).enter_delay(wait)
        } else {
            // It slides on the column's spring at once; its glyph fades in on the short one once
            // its turn in the cascade comes. (A delay of its own keeps Rune from folding the fade
            // into the sliding parent's entrance.)
            glyph = glyph.transition(Transition::asymmetric(fade, Transition::identity()).springs(SpringPair::new(quick, quick))).enter_delay(wait.max(1e-4));
            col.transition(Transition::asymmetric(Transition::offset(c.dx, 0.0).combined(Transition::opacity()), Transition::opacity()).springs(SpringPair::new(self.spring, quick)))
        };
        let spacer = el().key(key_buf.with_suffix(".s")).h(self.h).transition(Transition::identity()).child(glyph);
        self.lead(col.child(spacer))
    }

    /// rolling-number's opt-in smear: the strip softened vertically (σ 0.035 line), blended in as
    /// the reel passes 4 rows a second and fully by 24, while the sharp strip gives way. Rune's
    /// blur is round, so the smear stacks four faint copies a fraction of a line apart rather
    /// than blurring sideways too.
    fn smear(&self, key_buf: &mut KeyBuf, w: &memory::Wheel, lo: i64, hi: i64, roll: Anim) -> (Option<rune::Sequence>, El) {
        const SMEAR_SUFFIXES: [&str; 4] = [".m0", ".m1", ".m2", ".m3"];
        let sigma = 0.035 * finite_non_neg(self.h);
        let (sharp, smear) = match w.curve(self.spring) {
            Curve::Hermite { duration, .. } => {
                let speed = wheel::cruise(self.spring);
                if speed.is_finite() && speed > 0.0 {
                    wheel::blur_beats(wheel::Roll::Cruise(speed.round().min(u32::MAX as f32) as u32), duration)
                } else {
                    (None, None)
                }
            }
            _ => {
                let travel = w.travel().abs();
                if travel.is_finite() {
                    wheel::blur_beats(wheel::Roll::FromRest(travel.round().min(12.0) as u64), self.d)
                } else {
                    (None, None)
                }
            }
        };
        // A new spec replays a one-shot sequence; the parity keeps a rebuild from replaying it.
        let delay = f64::from(finite_non_neg(w.delay)) + (w.rolls % 2) as f64 * 1e-6;
        let replay = |s: &'static [rune::Beat]| rune::Sequence::new(s).delay(delay);
        let mut layer = el().key(key_buf.with_suffix(".m")).absolute(0.0, 0.0).w_full().h_full().transition(Transition::identity()).opacity(0.0);
        if let Some(beats) = smear.filter(|_| w.rolls > 0) {
            layer = layer.opacity(1.0).sequence(replay(beats));
        }
        for (suffix, dy) in SMEAR_SUFFIXES.into_iter().zip([-1.5_f32, -0.5, 0.5, 1.5]) {
            layer = layer.child(self.build_reel(key_buf, suffix, w, lo, hi, roll, dy * sigma).opacity(0.3));
        }
        (sharp.filter(|_| w.rolls > 0).map(replay), layer)
    }
}

#[cfg(test)]
#[path = "rolling_text/tests.rs"]
mod tests;
