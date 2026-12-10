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
pub(super) struct Tally {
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
    pub(super) fn add(&mut self, t: f64, input: bool, asked: Result<Vec<u32>, &'static str>, checked: Option<(usize, f32)>) {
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
    pub(super) fn report(&mut self) -> Result<(), String> {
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

/// Streams one log line without a per-step `serde_json::Value` tree, keys in the sorted order
/// `serde_json::json!` printed them in: `differ` and `worst` are `null` when nothing was compared,
/// and a `worst` that isn't finite is `"inf"`.
fn write_row(
    log: &mut dyn std::io::Write,
    t: f64,
    input: bool,
    why: &str,
    checked: Option<(usize, f32)>,
) -> std::io::Result<()> {
    log.write_all(b"{\"differ\":")?;
    serde_json::to_writer(&mut *log, &checked.map(|(n, _)| n))?;
    write!(log, ",\"input\":{input},\"t\":")?;
    serde_json::to_writer(&mut *log, &t)?;
    log.write_all(b",\"why\":")?;
    serde_json::to_writer(&mut *log, why)?;
    log.write_all(b",\"worst\":")?;
    match checked {
        None => log.write_all(b"null")?,
        Some((_, d)) if d.is_finite() => serde_json::to_writer(&mut *log, &f64::from(d))?,
        Some(_) => log.write_all(b"\"inf\"")?,
    }
    log.write_all(b"}\n")
}
