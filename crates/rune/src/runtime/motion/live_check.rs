//! `Tx::live_only` skip accounting and debug stale-view checks.
use super::*;

/// Seconds after a commit before debug builds check a `Tx::live_only` event (`skip_view`).
#[cfg(debug_assertions)]
const LIVE_ONLY_CHECK: f64 = 0.25;

impl RuntimeCore {
    /// Events whose handler called [`Tx::live_only`] and so didn't re-run the view, since the
    /// runtime started.
    pub fn live_only_events(&self) -> u64 {
        self.frame.live_only_skips
    }

    /// Whether debug builds check `Tx::live_only` handlers (on by default): a live-only event
    /// a quarter second or more after the last commit still commits, and Rune warns when the
    /// view built something else. A test counting commits turns it off. Release builds never
    /// check.
    pub fn check_live_only(&mut self, on: bool) {
        #[cfg(debug_assertions)]
        { self.frame.live_only_check = on; }
        let _ = on;
    }

    /// The stale-view warnings debug builds have printed for `Tx::live_only` handlers, each
    /// naming the element and property that differed, so a test can assert there are none.
    /// Always empty in release builds.
    pub fn live_only_warnings(&self) -> &[String] {
        #[cfg(debug_assertions)]
        { self.frame.live_only_warnings() }
        #[cfg(not(debug_assertions))]
        { &[] }
    }

    /// An event whose handler called `Tx::live_only`: false, so it doesn't commit, while this
    /// frame still latches the live values it set. Debug builds check one such event a quarter
    /// second after the last commit by committing anyway (true) and comparing what it built.
    pub(in crate::runtime) fn skip_view(&mut self, label: impl std::fmt::Display) -> bool {
        #[cfg(debug_assertions)]
        if self.frame.live_only_check && self.clock - self.commit.last_commit_clock() >= LIVE_ONLY_CHECK {
            if self.frame.live_check.is_none() { self.frame.live_check = Some((label.to_string(), self.view_print())); }
            self.frame.live_checks += 1;
            if self.frame.has_live_subscriptions() { self.frame.live.set(); }
            return true;
        }
        let _ = label;
        self.frame.live_only_skips += 1;
        if self.frame.has_live_subscriptions() { self.frame.live.set(); }
        false
    }

    /// Whether the commit about to run is a live-only check's, which builds what skipping it
    /// would have left on screen, so virtual lists keep their mounted rows.
    pub(in crate::runtime) fn checking_live_only(&self) -> bool {
        #[cfg(debug_assertions)]
        { self.frame.live_check.is_some() }
        #[cfg(not(debug_assertions))]
        { false }
    }

    /// What the last commit built: each element's path, layout, colours and text. Live values
    /// are left out, since a commit rebuilds them from the view and the next latch sets them.
    #[cfg(debug_assertions)]
    pub(in crate::runtime) fn view_print(&self) -> ViewPrint {
        ViewPrint(self.tree.nodes.iter()
            // Retained exits can disappear between commits without a model change.
            .filter(|n| !self.is_exiting(n.id))
            .map(|n| {
                let live = super::paint_tracks::live_colors(n);
                let mut text = n.text().cloned();
                if live.text && let Some(t) = &mut text { t.color = Color::TRANSPARENT; }
                let input_text = n.text_spec()
                    .filter(|t| t.is_input_plain_content() && !t.redacted)
                    .and_then(|_| n.input.as_deref().map(|i| i.edit.text.clone()));
                NodePrint {
                    path: n.path.to_string(),
                    target: n.target,
                    fill: (!live.fill).then_some(n.vis.fill),
                    border: (if live.border { Color::TRANSPARENT } else { n.vis.border() }, n.vis.border_width()),
                    opacity: n.vis.opacity,
                    radius: n.vis.radii(),
                    text,
                    input_text,
                }
            })
            .collect())
    }

    /// After the commit a live-only check forced: warn when the view built something else, as
    /// it does when the handler changed state the view reads. Names the first element that
    /// differs and what about it, once per handler, element and property.
    #[cfg(debug_assertions)]
    pub(in crate::runtime) fn compare_live_check(&mut self, check: Option<(String, ViewPrint)>) {
        let Some((handler, before)) = check else { return };
        let Some(d) = before.first_difference(&self.view_print()) else { return };
        use std::fmt::Write as _;
        let mut warning = format!(
            "rune: {handler} called Tx::live_only, but the view built something else after it: {} of {:?}",
            d.what, d.path
        );
        if self.frame.live_only_warnings.iter().any(|w| w.starts_with(&warning)) { return; }
        if let Some((was, now)) = d.values {
            write!(&mut warning, " went from {was} to {now}").ok();
        }
        warning.push_str(
            ". The handler may have changed state the view reads, which stays stale until another event \
             commits. Set only Live values in a live-only handler; for a time-dependent view, disable this heuristic \
             with check_live_only(false).",
        );
        eprintln!("{warning}");
        self.frame.live_only_warnings.push(warning);
    }
}

/// What a commit built, node by node, taken only while a live-only check runs.
#[cfg(debug_assertions)]
pub(crate) struct ViewPrint(Vec<NodePrint>);

#[cfg(debug_assertions)]
struct NodePrint {
    path: String,
    target: [f32; 4],
    /// `None` while a `Live` sets it.
    fill: Option<Color>,
    border: (Color, f32),
    opacity: f32,
    radius: [f32; 4],
    text: Option<crate::cold::SharedBox<TextSpec>>,
    input_text: Option<String>,
}

/// The first element whose build differs: what differs, and the two values where they're short.
#[cfg(debug_assertions)]
#[derive(Debug, PartialEq)]
pub(crate) struct Difference {
    pub path: String,
    pub what: &'static str,
    pub values: Option<(String, String)>,
}

#[cfg(debug_assertions)]
impl ViewPrint {
    pub(crate) fn first_difference(&self, after: &ViewPrint) -> Option<Difference> {
        let (a, b) = (&self.0, &after.0);
        let has = |list: &[NodePrint], path: &str| list.iter().any(|n| n.path == path);
        let node = |what, path: &str| Difference { path: path.to_owned(), what, values: None };
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            let (x, y) = (&a[i], &b[j]);
            if x.path == y.path {
                if let Some(d) = x.difference(y) { return Some(d); }
                i += 1;
                j += 1;
            } else if !has(b, &x.path) {
                return Some(node("removed element", &x.path));
            } else if !has(a, &y.path) {
                return Some(node("added element", &y.path));
            } else {
                return Some(node("order", &x.path));
            }
        }
        a.get(i).map(|x| node("removed element", &x.path)).or_else(|| b.get(j).map(|y| node("added element", &y.path)))
    }
}

/// A property's hash, comparing floats by their bits as the check always has.
#[cfg(debug_assertions)]
fn key(f: impl FnOnce(&mut std::hash::DefaultHasher)) -> u64 {
    use std::hash::Hasher;
    let mut h = std::hash::DefaultHasher::new();
    f(&mut h);
    h.finish()
}

#[cfg(debug_assertions)]
fn bits<const N: usize>(xs: &[f32; N]) -> [u32; N] {
    xs.map(f32::to_bits)
}

#[cfg(debug_assertions)]
fn rgba(c: Color) -> [u32; 4] {
    bits(&[c.r, c.g, c.b, c.a])
}

#[cfg(debug_assertions)]
struct ColorHex(Color);

#[cfg(debug_assertions)]
impl std::fmt::Display for ColorHex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let byte = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
        write!(
            f,
            "#{:02x}{:02x}{:02x}{:02x}",
            byte(srgb_encode(self.0.r)),
            byte(srgb_encode(self.0.g)),
            byte(srgb_encode(self.0.b)),
            byte(self.0.a),
        )
    }
}

/// `#rrggbbaa` in sRGB.
#[cfg(debug_assertions)]
fn colour(c: Color) -> String {
    ColorHex(c).to_string()
}

#[cfg(debug_assertions)]
fn points(xs: &[f32]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(xs.len() * 6 + 2);
    out.push('[');
    for (i, x) in xs.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write!(&mut out, "{x:.1}").ok();
    }
    out.push(']');
    out
}

#[cfg(debug_assertions)]
fn snippet_str(t: &TextSpec, content: &str) -> String {
    if t.redacted { return "[redacted]".into(); }
    if t.cold.live.is_some() { return "(live)".into(); }
    const MAX: usize = 40;
    let cut = if content.is_ascii() {
        (content.len() > MAX).then_some(MAX)
    } else {
        content.char_indices().nth(MAX).map(|(at, _)| at)
    };
    match cut {
        Some(at) => {
            let mut out = format!("{:?}", &content[..at]);
            out.pop();
            out.push('…');
            out.push('"');
            out
        }
        None => format!("{content:?}"),
    }
}

#[cfg(debug_assertions)]
impl NodePrint {
    fn difference(&self, now: &NodePrint) -> Option<Difference> {
        use std::hash::Hash;
        type Part = (&'static str, fn(&NodePrint) -> u64, fn(&NodePrint) -> String);
        let parts: [Part; 5] = [
            ("layout rect", |n| key(|h| bits(&n.target).hash(h)), |n| points(&n.target)),
            ("fill", |n| key(|h| n.fill.map(rgba).hash(h)), |n| n.fill.map_or_else(|| "(live)".into(), colour)),
            ("border", |n| key(|h| (rgba(n.border.0), n.border.1.to_bits()).hash(h)), |n| format!("{} {:.1}pt", ColorHex(n.border.0), n.border.1)),
            ("opacity", |n| key(|h| n.opacity.to_bits().hash(h)), |n| format!("{:.3}", n.opacity)),
            ("radius", |n| key(|h| bits(&n.radius).hash(h)), |n| points(&n.radius)),
        ];
        let differs = |(what, k, show): &Part| (k(self) != k(now)).then(|| Difference {
            path: self.path.clone(), what, values: Some((show(self), show(now))),
        });
        if let Some(d) = parts.iter().find_map(differs) { return Some(d); }
        let (a, b) = match (&self.text, &now.text) {
            (None, None) => return None,
            (Some(a), Some(b)) => (a, b),
            (a, b) => {
                let show = |t: &Option<crate::cold::SharedBox<TextSpec>>, inp: Option<&str>| {
                    t.as_ref().map_or_else(|| "no text".into(), |t| snippet_str(t, inp.unwrap_or(t.content.as_str())))
                };
                return Some(Difference { path: self.path.clone(), what: "text", values: Some((show(a, self.input_text.as_deref()), show(b, now.input_text.as_deref()))) });
            }
        };
        let (ca, cb) = (self.input_text.as_deref().unwrap_or(a.content.as_str()), now.input_text.as_deref().unwrap_or(b.content.as_str()));
        if key(|h| a.cold.live.is_none().then_some(ca).hash(h)) != key(|h| b.cold.live.is_none().then_some(cb).hash(h)) {
            return Some(Difference { path: self.path.clone(), what: "text", values: Some((snippet_str(a, ca), snippet_str(b, cb))) });
        }
        type TextPart = (&'static str, fn(&TextSpec) -> u64, Option<fn(&TextSpec) -> String>);
        let parts: [TextPart; 35] = [
            ("text colour", |t| key(|h| rgba(t.color).hash(h)), Some(|t| colour(t.color))),
            ("text style", |t| key(|h| bits(&[t.style.size, t.style.weight]).hash(h)), Some(|t| format!("{:.1}pt weight {}", t.style.size, t.style.weight))),
            ("text indent", |t| u64::from(if t.cold.text_indent == 0.0 { 0 } else { t.cold.text_indent.to_bits() }), Some(|t| format!("{:.1}pt", t.cold.text_indent))),
            ("hanging indent", |t| { let (tag, b) = t.cold.hanging_indent.hash_bits(); u64::from(b) | (u64::from(tag) << 32) }, Some(|t| match t.cold.hanging_indent { crate::text::HangingIndent::None => "none".into(), crate::text::HangingIndent::Points(pt) => format!("{pt:.1}pt"), crate::text::HangingIndent::Chars(n) => format!("{n}ch") })),
            ("line layouts", |t| crate::text::mix_line_layouts(0, &t.cold.line_layouts), Some(|t| format!("{} lines", t.cold.line_layouts.len()))),
            ("vertical align", |t| t.cold.align_y as u64, Some(|t| format!("{:?}", t.cold.align_y))),
            ("pills", |t| key(|h| for p in &t.cold.pills {
                (
                    p.start,
                    p.end,
                    p.icon.map(|i| i.name),
                    p.icon_anim_rate,
                    p.icon_playback,
                    p.image.as_ref().map(crate::pixels::Pixels::signature),
                    p.bg,
                    p.fg,
                    p.ring.map(|(c, w)| (c, w.to_bits())),
                    p.radius.map(f32::to_bits),
                    p.pad_x.map(f32::to_bits),
                    p.margin_x.map(f32::to_bits),
                ).hash(h);
                p.bare.as_ref().map(|b| (b.size.to_bits(), b.gap.to_bits(), b.radius.to_bits(), b.image.as_ref().map(crate::pixels::Pixels::signature), b.replace.map(|r| bits(&[r.width, r.ascent, r.descent, r.rise, r.bleed])), b.label.as_deref(), b.help.as_deref())).hash(h);
            }), None),
            ("rings", |t| key(|h| for &(a, b, c, w) in &t.cold.rings { (a, b, c, w.to_bits()).hash(h) }), None),
            ("strikes", |t| key(|h| t.cold.strikes.hash(h)), None),
            ("double strikes", |t| key(|h| t.cold.double_strikes.hash(h)), None),
            ("double underlines", |t| key(|h| t.cold.double_underlines.hash(h)), None),
            ("overlines", |t| key(|h| t.cold.overlines.hash(h)), None),
            ("text decorations", |t| key(|h| t.cold.text_decorations.hash(h)), None),
            ("span boxes", |t| key(|h| for b in &t.cold.span_boxes {
                (
                    b.start,
                    b.end,
                    b.style.bg_color(),
                    b.style.pad_left().to_bits(),
                    b.style.pad_right().to_bits(),
                    b.style.pad_top().to_bits(),
                    b.style.pad_bottom().to_bits(),
                    b.style.corner_radii().map(f32::to_bits),
                    b.style.border_ring().map(|(c, w)| (c, w.to_bits())),
                    b.style.is_open_start(),
                    b.style.is_open_end(),
                ).hash(h);
            }), None),
            ("inline boxes", |t| key(|h| for b in &t.cold.inline_boxes {
                (
                    b.at,
                    b.slot.width().to_bits(),
                    b.slot.height().to_bits(),
                    b.slot.alignment(),
                    b.slot.baseline_offset().map(f32::to_bits),
                    b.child,
                ).hash(h);
            }), None),
            ("trailing on last line", |t| key(|h| t.cold.trailing_last_line.map(|tr| (tr.gap.to_bits(), tr.child)).hash(h)), None),
            ("line widgets", |t| key(|h| for w in &t.cold.line_widgets {
                (w.at, w.height.to_bits(), w.child, w.auto).hash(h);
            }), None),
            ("highlights", |t| key(|h| for hl in &t.cold.highlights {
                (hl.start, hl.end, hl.authored_start, hl.authored_end).hash(h);
                (
                    hl.bg, hl.fg, hl.pad.to_bits(), &hl.key,
                    hl.ring.map(|(c, w)| (c, w.to_bits())),
                    hl.caret_width.to_bits(), hl.caret_inset.to_bits(), hl.caret_upstream,
                ).hash(h);
            }), None),
            ("line fills", |t| key(|h| t.cold.line_fills.hash(h)), None),
            ("no-wrap ranges", |t| key(|h| t.cold.no_wrap_ranges.hash(h)), None),
            ("text source", |t| key(|h| (t.case(), t.cold.live.is_none().then_some(&t.cold.source)).hash(h)), None),
            ("text case ranges", |t| key(|h| t.cold.case_ranges.hash(h)), None),
            ("concealed ranges", |t| key(|h| t.cold.concealed.hash(h)), None),
            ("replacement ranges", |t| key(|h| t.cold.replacements.hash(h)), None),
            ("a11y replacement ranges", |t| key(|h| t.cold.a11y_replacements.hash(h)), None),
            ("text stroke", |t| key(|h| t.cold.text_stroke.map(|s| (s.width.to_bits(), rgba(s.color))).hash(h)), None),
            ("text shadows", |t| key(|h| for sh in &t.cold.text_shadows {
                (sh.x.to_bits(), sh.y.to_bits(), sh.blur.to_bits(), rgba(sh.color)).hash(h);
            }), None),
            ("text gradient", |t| key(|h| t.cold.text_gradient.hash(h)), None),
            ("text path", |t| key(|h| t.cold.text_path.as_deref().map(crate::TextPath::hash_bits).hash(h)), None),
            ("span styles", |t| key(|h| t.cold.span_styles.hash(h)), None),
            ("font features", |t| key(|h| t.cold.font_features.hash(h)), None),
            ("mono tab columns", |t| u64::from(t.cold.mono_tab_columns.get()), None),
            ("text helps", |t| key(|h| for th in &t.cold.helps {
                (th.start, th.end, &th.text, th.side.map(|s| s as u8), th.delay.map(f64::to_bits)).hash(h);
            }), None),
            ("line height mode", |t| t.cold.line_height_mode as u64, Some(|t| format!("{:?}", t.cold.line_height_mode))),
            ("text columns", |t| key(|h| t.cold.text_columns.hash_bits().hash(h)), None),
        ];
        parts.iter().find(|(_, k, _)| k(a) != k(b)).map(|&(what, _, show)| Difference {
            path: self.path.clone(),
            what,
            values: show.map(|s| (s(a), s(b))),
        })
    }
}

/// Folds one handler's `Tx::live_only` into its event's: live-only when every handler that
/// took the event said so.
pub(crate) fn fold_live(live: &mut Option<bool>, took: bool, one: &Tx) {
    if took { *live = Some(live.unwrap_or(true) && one.live_only); }
}

/// Folds one handler's `Tx::local_only` / `Tx::live_only` into its event's: stays local when
/// every handler that took the event asked for `local_only` or `live_only`.
pub(crate) fn fold_local(local: &mut Option<bool>, took: bool, one: &Tx) {
    if took { *local = Some(local.unwrap_or(true) && one.stays_local()); }
}
