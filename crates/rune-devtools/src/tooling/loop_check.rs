//! `RUNE_LOOP_CHECK=1` in a headless run: every frame no script event reached asks for a
//! loop-only step (`Runtime::loop_step`) before the ordinary frame, on the virtual clock, on any
//! platform. A step that could run is compared with the ordinary frame that runs instead
//! (`Runtime::loop_checked`: the instances that differ and by how much at most); a step that
//! couldn't says why. The run ends with the tally on stderr, and fails (exit 3) when it compared no step or any
//! step differed. `RUNE_LOOP_CHECK_LOG=<file>`
//! writes one line per frame asked (`{"t", "input", "why", "differ", "worst"}`).

use std::collections::BTreeMap;
use std::io::Write as _;

#[derive(Default)]
#[doc(hidden)] pub struct Tally {
    checked: usize,
    differ: usize,
    most: usize,
    worst: f32,
    why: BTreeMap<(bool, &'static str), usize>,
    log: Option<std::io::BufWriter<std::fs::File>>,
    opened: bool,
}

impl Tally {
    /// The step asked before the frame at `t` (seconds), after a script's event or not, and what
    /// `loop_checked` found after it.
    #[doc(hidden)] pub fn add(&mut self, t: f64, input: bool, asked: Result<Vec<u32>, &'static str>, checked: Option<(usize, f32)>) {
        if !self.opened {
            self.opened = true;
            self.log = std::env::var_os("RUNE_LOOP_CHECK_LOG").and_then(|p| std::fs::File::create(p).ok()).map(std::io::BufWriter::new);
        }
        let why = match asked { Ok(_) => "stepped", Err(why) => why };
        *self.why.entry((input, why)).or_default() += 1;
        if let Some((n, d)) = checked {
            self.checked += 1;
            if n > 0 { self.differ += 1; }
            self.most = self.most.max(n);
            self.worst = self.worst.max(d);
        }
        if let Some(log) = self.log.as_mut() {
            write_row(log, t, input, why, checked).ok();
        }
    }

    /// Prints the tally, and returns `Ok(())` when the check passed (compared at least one step
    /// and none differed) or wasn't requested (`RUNE_LOOP_CHECK` unset), or `Err(reason)` when it
    /// failed (`App::run` exits 3; `App::try_run` returns `Err`).
    #[doc(hidden)] pub fn report(&mut self) -> Result<(), String> {
        if !self.opened { return Ok(()); }
        if let Some(log) = self.log.as_mut() { log.flush().ok(); }
        let mut why = String::new();
        for (idx, ((input, w), n)) in self.why.iter().enumerate() {
            if idx > 0 { why.push_str(", "); }
            if *input { why.push_str("after an event, "); }
            std::fmt::Write::write_fmt(&mut why, format_args!("{w}: {n}")).ok();
        }
        eprintln!("rune: loop check: {} steps checked against ordinary frames, {} differ (at most {} instances, largest difference {}); asked: {why}",
            self.checked, self.differ, self.most, self.worst);
        let fail = if self.checked == 0 { Some("no step was checked (every frame was refused: see why above)".to_owned()) }
            else if self.differ > 0 { Some(format!("{} steps differ from the ordinary frame", self.differ)) } else { None };
        match fail {
            Some(why) => {
                eprintln!("rune: loop check FAILED: {why}");
                Err(format!("loop check failed: {why}"))
            }
            None => {
                eprintln!("rune: loop check passed");
                Ok(())
            }
        }
    }
}

#[doc(hidden)] pub struct IoSink<'a> {
    out: &'a mut dyn std::io::Write,
    err: std::io::Result<()>,
}

impl rune_json::JsonSink for IoSink<'_> {
    fn push_str(&mut self, s: &str) {
        if self.err.is_ok() {
            self.err = self.out.write_all(s.as_bytes());
        }
    }

    fn push_char(&mut self, ch: char) {
        if self.err.is_ok() {
            let mut buf = [0u8; 4];
            self.err = self.out.write_all(ch.encode_utf8(&mut buf).as_bytes());
        }
    }
}

fn format_row(
    sink: &mut IoSink<'_>,
    t: f64,
    input: bool,
    why: &str,
    checked: Option<(usize, f32)>,
) -> Result<(), rune_json::JsonError> {
    let mut w = rune_json::JsonWriter::compact(sink);
    w.begin_object()?;
    match checked {
        Some((n, _)) => w.field_u64("differ", n as u64)?,
        None => w.field_null("differ")?,
    }
    w.field_bool("input", input)?;
    if t.is_finite() {
        w.field_f64("t", t)?;
    } else {
        w.field_null("t")?;
    }
    w.field_str("why", why)?;
    match checked {
        None => w.field_null("worst")?,
        Some((_, d)) if d.is_finite() => w.field_f64("worst", f64::from(d))?,
        Some(_) => w.field_str("worst", "inf")?,
    }
    w.end_object()?;
    w.finish()
}

/// Streams one log line without a per-step `rune_json::Value` tree, with keys in sorted ASCII
/// order: `differ` and `worst` are `null` when nothing was compared, and a `worst` that isn't
/// finite is `"inf"`.
fn write_row(
    log: &mut dyn std::io::Write,
    t: f64,
    input: bool,
    why: &str,
    checked: Option<(usize, f32)>,
) -> std::io::Result<()> {
    let mut sink = IoSink { out: log, err: Ok(()) };
    let res = format_row(&mut sink, t, input, why, checked);
    sink.err?;
    res.map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    sink.out.write_all(b"\n")
}
