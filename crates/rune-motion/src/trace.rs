//! motion-lint JSONL traces, written from what was actually presented (post-snap, post-mask), with
//! exact "this was animated on purpose" intent bits. Same format apps write
//! and `motion-lint analyze` reads.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::props::{NodeId, PropId, prop};
use crate::scene::Presented;
use crate::store::{FxMap, MotionEvent};
use crate::value::Rect;

/// Delta-encoded motion-lint scalar channels. Values hold until sampled again or removed.
#[derive(Default)]
pub struct TraceChannels {
    ids: FxMap<String, usize>,
    channels: Vec<Channel>,
}

struct Channel {
    name: String,
    kind: String,
    value: Option<f64>,
    previous: Option<f64>,
    described: bool,
    owner: Option<(u32, &'static str)>,
}

impl TraceChannels {
    /// `kind` is motion-lint's `position`, `level`, or `phase`. Non-finite samples are ignored.
    pub fn sample(&mut self, name: &str, kind: &str, value: f32) {
        if !value.is_finite() { return; }
        assert!(matches!(kind, "position" | "level" | "phase"), "unknown trace channel kind");
        let i = if let Some(&i) = self.ids.get(name) { i } else {
            let i = self.channels.len();
            self.ids.insert(name.to_owned(), i);
            self.channels.push(Channel { name: name.to_owned(), kind: kind.to_owned(), value: None, previous: None, described: false, owner: None });
            i
        };
        let channel = &mut self.channels[i];
        if channel.kind != kind { kind.clone_into(&mut channel.kind); channel.described = false; }
        channel.value = Some((f64::from(value) * 1e4).round() / 1e4);
    }

    pub fn remove(&mut self, name: &str) {
        if let Some(&i) = self.ids.get(name) { self.channels[i].value = None; }
    }

    /// Associates an effect channel with its element for visibility gating.
    pub fn owner(&mut self, name: &str, owner: u32, unit: &'static str) {
        if let Some(&i) = self.ids.get(name) {
            let channel = &mut self.channels[i];
            if channel.owner != Some((owner, unit)) { channel.owner = Some((owner, unit)); channel.described = false; }
        }
    }

    /// Appends optional `cm`, `c`, and `cg` fields to an open JSON object.
    pub fn write_json(&mut self, line: &mut String) {
        if self.channels.is_empty() {
            return;
        }
        let mut metas = String::new();
        let mut values = String::new();
        let mut gone = String::new();
        let len = self.channels.len();
        for (i, channel) in self.channels.iter_mut().enumerate() {
            let id = i + 1;
            if let Some(value) = channel.value {
                if !channel.described {
                    if !metas.is_empty() {
                        metas.push(',');
                    }
                    write!(
                        metas,
                        r#"{{"id":{id},"name":{},"kind":{}"#,
                        JsonStr(&channel.name),
                        JsonStr(&channel.kind)
                    )
                    .ok();
                    if let Some((owner, unit)) = channel.owner {
                        write!(metas, r#", "owner":{owner},"unit":{}"#, JsonStr(unit)).ok();
                    }
                    metas.push('}');
                    channel.described = true;
                }
                if channel.previous != Some(value) {
                    if values.is_empty() {
                        values.reserve((len - i).saturating_mul(16));
                    } else {
                        values.push(',');
                    }
                    write!(values, "[{id},{value}]").ok();
                }
            } else if channel.previous.is_some() {
                if !gone.is_empty() {
                    gone.push(',');
                }
                write!(gone, "{id}").ok();
            }
            channel.previous = channel.value;
        }
        for (key, values) in [("cm", metas), ("c", values), ("cg", gone)] {
            if !values.is_empty() {
                // `key` is a plain ASCII literal, so quoting it by hand matches `{key:?}`.
                line.reserve(key.len() + values.len() + 6);
                line.push_str(",\"");
                line.push_str(key);
                line.push_str("\":[");
                line.push_str(&values);
                line.push(']');
            }
        }
    }
}

/// motion-lint element flag bits (motion-lint's `Flags`).
pub mod flags {
    pub const ANIMATED: u32 = 1;
    pub const ANCESTOR_ANIMATED: u32 = 2;
    pub const SCROLLING: u32 = 4;
    pub const CLIPPED: u32 = 8;
    pub const FILTERED: u32 = 16;
    /// Runs a loop of its own (`El::looping`: a spinner, a sheen, a busy ring's dots), whose
    /// wraps and turns are its design, however briefly it shows.
    pub const LOOPING: u32 = 32;
    /// Draws nothing and holds nothing: a hit or hover zone, a spacer.
    pub const BLANK: u32 = 64;
    /// Airborne launch, matched flight, or text flight.
    pub const FLYING: u32 = 128;
}

/// motion-lint intent classes (motion-lint's `Intent`): in flags at `<< 8` (own) and `<< 16`
/// (ancestor), and in `ai` intent records.
pub struct Intent;

impl Intent {
    pub const POSITION: u32 = 1;
    pub const SIZE: u32 = 2;
    pub const OPACITY: u32 = 4;
    pub const SHAPE: u32 = 8;
    pub const TRANSITION: u32 = 16;
    pub const REVEAL: u32 = 32;
    pub const CONTENTS: u32 = 64;

    /// The intent class a built-in property's animation declares.
    pub fn for_prop(p: PropId) -> u32 {
        match p {
            x if x == prop::FRAME.id || x == prop::TRAVEL.id => Self::POSITION | Self::SIZE,
            x if x == prop::OFFSET.id || x == prop::ROTATION.id || x == prop::SCROLL.id => Self::POSITION,
            x if x == prop::OPACITY.id => Self::OPACITY,
            x if x == prop::SCALE.id => Self::SIZE | Self::TRANSITION,
            x if x == prop::BLUR.id => Self::TRANSITION,
            x if x == prop::RADIUS.id => Self::SHAPE,
            x if x == prop::FILL.id => Self::CONTENTS,
            x if x == prop::MASK.id => Self::REVEAL,
            x if x == prop::PRESENCE.id || x == prop::PRESENCE_OPACITY.id => Self::TRANSITION | Self::OPACITY,
            _ => Self::CONTENTS,
        }
    }
}

/// The trace's header line.
#[derive(Clone, Debug)]
pub struct TraceHeader {
    pub launch: String,
    pub width: f32,
    pub height: f32,
    pub hz: f32,
    pub scale: f32,
}

/// Locks `m`, taking back the data a panicking writer left behind instead of panicking on it.
/// A private two-liner rather than a Rune dependency, which `rune-motion` must not take.
fn unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A `Write` that keeps everything in shared memory, for tests (`trace.contents()`).
#[derive(Clone, Default)]
pub struct SharedBuffer(Arc<Mutex<Vec<u8>>>);

impl SharedBuffer {
    pub fn contents(&self) -> String {
        String::from_utf8_lossy(&unpoisoned(&self.0)).into_owned()
    }
}

impl Write for SharedBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        unpoisoned(&self.0).extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Retained byte-capacity target for reused `metas` and `elems` scratch strings, trimmed back with
/// 2x hysteresis (`> 2 * MAX_SCRATCH_CAP`) after spike frames.
const MAX_SCRATCH_CAP: usize = 256 * 1024;
/// Retained entry-capacity target for the reused `intent_rects` lookup map, trimmed back with 2x
/// hysteresis (`> 8192`, above `hashbrown`'s 7168-entry rounding for 4096) after spike frames.
const MAX_INTENT_RECTS_CAP: usize = 4096;
/// Minimum `intents` count before indexing `presented` rects in `intent_rects`.
const INTENT_INDEX_MIN_INTENTS: usize = 4;
/// Minimum `presented` count before indexing `presented` rects in `intent_rects`.
const INTENT_INDEX_MIN_PRESENTED: usize = 16;

/// A traced element's name and namespace, both optional and static.
type Described = (Option<&'static str>, Option<(&'static str, &'static str)>);

/// Writes one JSONL line per frame. Only elements whose presented state changed are written;
/// unmounted ones go in `g`.
pub struct MotionTrace {
    out: Box<dyn Write + Send>,
    next_id: u32,
    ids: FxMap<u64, u32>,
    states: FxMap<u32, [f32; 12]>,
    last_t: Option<f64>,
    hz: f64,
    time_scale: f32,
    line: String,
    metas: String,
    elems: String,
    intent_rects: HashMap<u64, Rect>,
    names: FxMap<u64, &'static str>,
    described: FxMap<u64, Described>,
    namespaces: FxMap<u64, (&'static str, &'static str)>,
    class: String,
    host: String,
    channels: TraceChannels,
    /// Pending [`Self::event`] texts back to back in one buffer, ending at `event_ends`, so an
    /// event costs no `String` of its own.
    events: String,
    event_ends: Vec<usize>,
}

impl MotionTrace {
    pub fn new(out: impl Write + Send + 'static, header: &TraceHeader) -> io::Result<MotionTrace> {
        let mut out: Box<dyn Write + Send> = Box::new(io::BufWriter::new(out));
        let width = finite_f32(header.width, 0.0);
        let height = finite_f32(header.height, 0.0);
        let hz = if header.hz.is_finite() && header.hz > 0.0 { header.hz } else { 60.0 };
        let scale = finite_f32(header.scale, 1.0);
        writeln!(
            out,
            r#"{{"type":"header","launch":{},"width":{},"height":{},"hz":{},"scale":{},"platform":"rune","units":"pt","clock":"virtual"}}"#,
            JsonStr(&header.launch),
            width,
            height,
            hz,
            scale
        )?;
        Ok(MotionTrace {
            out,
            next_id: 1,
            ids: FxMap::default(),
            states: FxMap::default(),
            last_t: None,
            hz: f64::from(hz).max(1.0),
            time_scale: 1.0,
            line: String::new(),
            metas: String::new(),
            elems: String::new(),
            intent_rects: HashMap::new(),
            names: FxMap::default(),
            described: FxMap::default(),
            namespaces: FxMap::default(),
            class: "rune".into(),
            host: "scene".into(),
            channels: TraceChannels::default(),
            events: String::new(),
            event_ends: Vec::new(),
        })
    }

    /// Opens `$RUNE_MOTION_TRACE` if it is set (one env read).
    pub fn from_env(header: &TraceHeader) -> Option<MotionTrace> {
        let path = std::env::var_os("RUNE_MOTION_TRACE")?;
        let file = std::fs::File::create(path).ok()?;
        MotionTrace::new(file, header).ok()
    }

    /// An in-memory trace and a handle to read it back.
    pub fn in_memory(header: &TraceHeader) -> (MotionTrace, SharedBuffer) {
        let buf = SharedBuffer::default();
        (MotionTrace::new(buf.clone(), header).expect("in-memory write"), buf)
    }

    /// The clock's time scale, written as `sc` so motion-lint counts the app's own frames.
    /// Non-finite values fall back to `1.0`.
    pub fn set_time_scale(&mut self, sc: f32) {
        self.time_scale = finite_f32(sc, 1.0);
    }

    /// Set before the first frame when comparing against another host (for example `pill`).
    pub fn host(mut self, host: impl Into<String>) -> Self {
        self.host = host.into();
        self
    }

    /// The comparison class. motion-lint pairs named elements by both `nm` and `cls`.
    /// Use the reference writer's class (e.g. `gpui`) for cross-renderer comparisons.
    pub fn class(mut self, class: impl Into<String>) -> Self {
        self.class = class.into();
        self
    }

    /// Overrides this node's class and host; None restores the writer's defaults.
    pub fn namespace(&mut self, node: NodeId, namespace: Option<(&'static str, &'static str)>) -> bool {
        if let Some(namespace) = namespace { self.namespaces.insert(node.0, namespace) != Some(namespace) }
        else { self.namespaces.remove(&node.0).is_some() }
    }

    /// Stable display name, independent of reconciliation identity. None restores the NodeId.
    pub fn name(&mut self, node: NodeId, name: Option<&'static str>) -> bool {
        if let Some(name) = name { self.names.insert(node.0, name) != Some(name) }
        else { self.names.remove(&node.0).is_some() }
    }

    pub fn channel(&mut self, name: &str, kind: &str, value: f32) {
        self.channels.sample(name, kind, value);
    }

    pub fn remove_channel(&mut self, name: &str) { self.channels.remove(name); }

    /// Recorded once, on the next frame. `format_args!` avoids eager string allocation.
    pub fn event(&mut self, event: impl std::fmt::Display) {
        write!(self.events, "{event}")
            .expect("a Display implementation returned an error unexpectedly");
        self.event_ends.push(self.events.len());
    }

    fn id(&mut self, node: NodeId) -> u32 {
        if let Some(&id) = self.ids.get(&node.0) {
            return id;
        }
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).expect("motion trace element id overflow");
        self.ids.insert(node.0, id);
        id
    }

    /// Writes one frame. `t` is animation time in seconds.
    pub fn frame(
        &mut self,
        t: f64,
        presented: &[Presented],
        gone: &[NodeId],
        events: &[MotionEvent],
        intents: &[(NodeId, u32, f32)],
    ) {
        let raw_t_ms = t * 1000.0;
        let t_ms = if raw_t_ms.is_finite() { raw_t_ms } else { 0.0 };
        let step_ms = 1000.0 / self.hz;
        let n = self.last_t.map_or(1, |last| {
            let frames = (t_ms - last) / step_ms;
            if frames.is_finite() { frames.round().max(1.0) as u64 } else { 1 }
        });
        self.last_t = Some(t_ms);
        let mut line = std::mem::take(&mut self.line);
        line.clear();
        write!(line, r#"{{"t":{},"n":{},"sc":{}"#, r3(t_ms), n, self.time_scale).ok();
        if !events.is_empty() || !self.event_ends.is_empty() {
            line.push_str(r#","ev":["#);
            for (k, e) in events.iter().enumerate() {
                if k > 0 {
                    line.push(',');
                }
                match *e {
                    MotionEvent::Settled { node, prop, .. } => {
                        write!(line, r#""settled {}:{}""#, node.0, prop.0).ok();
                    }
                    MotionEvent::Completed { token, finished, .. } => {
                        write!(
                            line,
                            r#""completed #{token}{}""#,
                            if finished { "" } else { " (replaced)" }
                        )
                        .ok();
                    }
                }
            }
            let mut start = 0;
            for (k, &end) in self.event_ends.iter().enumerate() {
                if k > 0 || !events.is_empty() {
                    line.push(',');
                }
                write!(line, "{}", JsonStr(&self.events[start..end])).ok();
                start = end;
            }
            self.events.clear();
            self.event_ends.clear();
            line.push(']');
        }
        let mut metas = std::mem::take(&mut self.metas);
        metas.clear();
        let mut elems = std::mem::take(&mut self.elems);
        elems.clear();
        for (idx, p) in presented.iter().enumerate() {
            let id = self.id(p.node);
            let name = self.names.get(&p.node.0).copied();
            let namespace = self.namespaces.get(&p.node.0).copied();
            if self.described.insert(p.node.0, (name, namespace)) != Some((name, namespace)) {
                if !metas.is_empty() {
                    metas.push(',');
                }
                let (class, host) = namespace.unwrap_or((&self.class, &self.host));
                write!(metas, r#"{{"id":{id},"cls":{},"nm":"#, JsonStr(class)).ok();
                match name {
                    Some(name) => {
                        write!(metas, "{}", JsonStr(name)).ok();
                    }
                    None => {
                        write!(metas, r#""{}""#, p.node.0).ok();
                    }
                }
                write!(metas, r#","host":{}"#, JsonStr(host)).ok();
                if let Some(parent) = p.parent {
                    let pv = self.id(parent);
                    write!(metas, r#","pv":{pv}"#).ok();
                }
                metas.push('}');
            }
            let r = p.rect;
            let ins = p.mask.inset.0;
            let mut s = [r.x, r.y, r.w, r.h, p.opacity, p.radius.0[0], p.flags as f32, f32::NAN, 0.0, 0.0, 0.0, 0.0];
            if ins.iter().any(|&v| v > 0.25) {
                s[7] = r.x + ins[0];
                s[8] = r.y + ins[1];
                s[9] = (r.w - ins[0] - ins[2]).max(0.0);
                s[10] = (r.h - ins[1] - ins[3]).max(0.0);
            }
            let rounded = s.map(|v| if v.is_nan() { v } else { (v * 100.0).round() / 100.0 });
            if self.states.get(&id).is_some_and(|old| same(old, &rounded)) {
                continue;
            }
            self.states.insert(id, rounded);
            if elems.is_empty() {
                elems.reserve((presented.len() - idx).saturating_mul(48));
            } else {
                elems.push(',');
            }
            write!(
                elems,
                "[{id},{},{},{},{},{},{},{}",
                r2(r.x),
                r2(r.y),
                r2(r.w),
                r2(r.h),
                r3(p.opacity as f64),
                r2(p.radius.0[0]),
                p.flags
            ).ok();
            if !s[7].is_nan() {
                write!(elems, ",{},{},{},{}", r2(s[7]), r2(s[8]), r2(s[9]), r2(s[10])).ok();
            }
            elems.push(']');
        }
        if !intents.is_empty() {
            line.push_str(r#","ai":["#);
            if intents.len() >= INTENT_INDEX_MIN_INTENTS
                && presented.len() >= INTENT_INDEX_MIN_PRESENTED
            {
                self.intent_rects.clear();
                self.intent_rects.reserve(presented.len());
                for p in presented {
                    self.intent_rects.entry(p.node.0).or_insert(p.rect);
                }
                for (k, &(node, bits, secs)) in intents.iter().enumerate() {
                    let id = self.id(node);
                    let rect = self.intent_rects.get(&node.0).copied().unwrap_or_default();
                    write_intent(&mut line, k, id, rect, bits, secs);
                }
                self.intent_rects.clear();
                if self.intent_rects.capacity() > MAX_INTENT_RECTS_CAP * 2 {
                    self.intent_rects.shrink_to(MAX_INTENT_RECTS_CAP);
                }
            } else {
                for (k, &(node, bits, secs)) in intents.iter().enumerate() {
                    let id = self.id(node);
                    let rect = presented
                        .iter()
                        .find(|p| p.node == node)
                        .map(|p| p.rect)
                        .unwrap_or_default();
                    write_intent(&mut line, k, id, rect, bits, secs);
                }
            }
            line.push(']');
        }
        if !metas.is_empty() {
            write!(line, r#","m":[{metas}]"#).ok();
        }
        if !elems.is_empty() {
            write!(line, r#","e":[{elems}]"#).ok();
        }
        restore_scratch(&mut self.metas, metas);
        restore_scratch(&mut self.elems, elems);
        if !gone.is_empty() {
            let mut wrote = false;
            for node in gone {
                self.described.remove(&node.0);
                self.names.remove(&node.0);
                self.namespaces.remove(&node.0);
                let Some(id) = self.ids.remove(&node.0) else { continue };
                self.states.remove(&id);
                if wrote {
                    line.push(',');
                } else {
                    line.push_str(r#","g":["#);
                    wrote = true;
                }
                write!(line, "{id}").ok();
            }
            if wrote {
                line.push(']');
            }
        }
        self.channels.write_json(&mut line);
        line.push('}');
        writeln!(self.out, "{line}").ok();
        self.line = line;
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

impl Drop for MotionTrace {
    fn drop(&mut self) {
        self.out.flush().ok();
    }
}

fn restore_scratch(slot: &mut String, mut buf: String) {
    buf.clear();
    if buf.capacity() > MAX_SCRATCH_CAP * 2 {
        buf.shrink_to(MAX_SCRATCH_CAP);
    }
    *slot = buf;
}

fn write_intent(line: &mut String, k: usize, id: u32, rect: Rect, bits: u32, secs: f32) {
    if k > 0 {
        line.push(',');
    }
    let dur_ms = finite_f32((secs * 1000.0).round(), 0.0);
    write!(
        line,
        "[{id},{},{},{},{},{bits},{}]",
        r2(rect.x),
        r2(rect.y),
        r2(rect.w),
        r2(rect.h),
        dur_ms
    )
    .ok();
}

fn same(a: &[f32; 12], b: &[f32; 12]) -> bool {
    a.iter().zip(b).all(|(x, y)| x == y || (x.is_nan() && y.is_nan()))
}

fn finite_f32(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

fn r2(v: f32) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    (f64::from(v) * 100.0).round() / 100.0
}

fn r3(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    let out = (v * 1000.0).round() / 1000.0;
    if out.is_finite() { out } else { v }
}

struct JsonStr<'a>(&'a str);

impl std::fmt::Display for JsonStr<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_char('"')?;
        for c in self.0.chars() {
            match c {
                '"' => f.write_str("\\\"")?,
                '\\' => f.write_str("\\\\")?,
                '\n' => f.write_str("\\n")?,
                c if (c as u32) < 0x20 => write!(f, "\\u{:04x}", c as u32)?,
                c => f.write_char(c)?,
            }
        }
        f.write_char('"')
    }
}

#[cfg(test)]
#[path = "trace_tests.rs"]
mod tests;
