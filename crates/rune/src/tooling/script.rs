//! Parsing a `--script`'s JSON into input events.

use super::*;

/// `{"text": …, "html": …, "rtf": …, "png": "path/to/image.png"}`, each optional, as another
/// app's clipboard would hold.
pub(crate) fn paste_content(e: &Value) -> crate::ClipboardContent {
    let mut content = crate::ClipboardContent::new(e["text"].as_str().unwrap_or(""));
    if let Some(html) = e["html"].as_str() { content = content.with_html(html); }
    if let Some(rtf) = e["rtf"].as_str() { content = content.with_rtf(rtf); }
    if let Some(path) = e["png"].as_str() {
        let bytes = std::fs::read(path).unwrap_or_else(|err| die(&format!("paste png {path}: {err}")));
        let image = crate::ClipboardImage::from_png(bytes).unwrap_or_else(|| die(&format!("paste png {path}: not a PNG, or over clipboard::MAX_IMAGE_BYTES")));
        content = content.with_image(image);
    }
    content
}

/// The longest moment a script may name: a day. A finite `1e300` would otherwise reach a
/// `Duration::from_secs_f64` or ask for an unbounded run.
const MAX_SCRIPT_SECS: f64 = 86_400.0;

impl Ev {
    /// An event at `t` that names no point: a window switch, a key, a menu pick. Gestures at an
    /// element or a point build their own, with the position they move to.
    fn at(t: f64, kind: Kind) -> Self {
        Ev { t, kind, pos: Pos::Rel(0.0, 0.0) }
    }
}

pub(crate) fn parse_script(list: Value) -> Vec<Ev> {
    let Value::Array(items) = list else { die("script must be an array of events or {\"events\": [...]}") };
    let mut out = Vec::new();
    for e in items {
        let t = event_time(&e);
        if parse_window(&e, t, &mut out) {
            continue;
        }
        if parse_focus(&e, t, &mut out) {
            continue;
        }
        if parse_lifecycle(&e, t, &mut out) {
            continue;
        }
        if parse_key(&e, t, &mut out) {
            continue;
        }
        if !e["paste"].is_null() {
            out.push(Ev::at(t, Kind::Paste(paste_event(&e))));
            continue;
        }
        if parse_files(&e, t, &mut out) {
            continue;
        }
        if parse_shortcut(&e, t, &mut out) {
            continue;
        }
        parse_pointer(&e, t, &mut out);
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    out
}

/// A script event's `"t"`, checked against what a run can hold: finite, not negative and within
/// [`MAX_SCRIPT_SECS`].
fn event_time(e: &Value) -> f64 {
    let t = e["t"].as_f64().unwrap_or(0.0);
    if !(t.is_finite() && (0.0..=MAX_SCRIPT_SECS).contains(&t)) {
        die(&format!("a script event's \"t\" must be between 0 and {MAX_SCRIPT_SECS} seconds: {t}"));
    }
    t
}

/// `{"window": "main"}` switches the active script window, alone, or (with `"key"`) hands over
/// to `{"type": "window"}`. Whether `e` was only that switch.
fn parse_window(e: &Value, t: f64, out: &mut Vec<Ev>) -> bool {
    if let Some(raw_window) = e.get("window").filter(|w| !w.is_null()) {
        let key = raw_window
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| die("a script event's \"window\" must be a non-empty window key string"));
        out.push(Ev::at(t, Kind::SelectWindow(key.to_owned())));
        let is_switch_only = e.as_object().is_some_and(|obj| {
            obj.keys().all(|k| k == "t" || k == "window" || (k == "type" && obj[k] == "window"))
        });
        if is_switch_only {
            return true;
        }
    }
    if e["type"] == "window" {
        let key = e["window"]
            .as_str()
            .or_else(|| e["key"].as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| die("a \"window\" event needs a non-empty \"window\" or \"key\""));
        out.push(Ev::at(t, Kind::SelectWindow(key.to_owned())));
        return true;
    }
    false
}

/// `{"focus": true}` and `{"focus_key": "…"}` (which may wait for the key first). Whether `e`
/// was one of them.
fn parse_focus(e: &Value, t: f64, out: &mut Vec<Ev>) -> bool {
    if let Some(focused) = e["focus"].as_bool() {
        out.push(Ev::at(t, Kind::Focus(focused)));
        return true;
    }
    if let Some(raw_key) = e.get("focus_key") && !raw_key.is_null() {
        let key = raw_key
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| die("a script event's \"focus_key\" must be a non-empty element key string"));
        let ring = match e.get("ring") {
            None | Some(Value::Null) => true,
            Some(v) => v.as_bool().unwrap_or_else(|| die("a script event's \"ring\" must be a boolean")),
        };
        if let Some(wait_s) = parse_wait_s(e.get("wait_s")) {
            out.push(Ev::at(t, Kind::AwaitKey { key: key.to_owned(), wait_s }));
        }
        out.push(Ev::at(t, Kind::FocusKey { key: key.to_owned(), ring }));
        return true;
    }
    false
}

/// Menus, reopen, power, close and quit requests, and links or files the system opened. Whether
/// `e` was one of them.
fn parse_lifecycle(e: &Value, t: f64, out: &mut Vec<Ev>) -> bool {
    if let Some(item) = e["menu"].as_str() {
        out.push(Ev::at(t, Kind::Menu(item.into())));
        return true;
    }
    if e["reopen"].as_bool() == Some(true) {
        out.push(Ev::at(t, Kind::Reopen));
        return true;
    }
    if let Some(power) = e["power"].as_str() {
        let event = match power {
            "sleep" | "will-sleep" | "will_sleep" => crate::PowerEvent::WillSleep,
            "wake" | "did-wake" | "did_wake" => crate::PowerEvent::DidWake {
                user: e["user"].as_bool().unwrap_or(true),
            },
            "dark-wake" | "dark_wake" => crate::PowerEvent::DidWake { user: false },
            "lock" | "screen-locked" | "screen_locked" => crate::PowerEvent::ScreenLocked,
            "unlock" | "screen-unlocked" | "screen_unlocked" => crate::PowerEvent::ScreenUnlocked,
            other => die(&format!("unknown power event {other:?}; expected sleep, wake, dark-wake, lock, or unlock")),
        };
        out.push(Ev::at(t, Kind::Power(event)));
        return true;
    }
    if e["close_request"].as_bool() == Some(true) {
        out.push(Ev::at(t, Kind::CloseRequest));
        return true;
    }
    if let Some(qr) = e.get("quit_request") {
        let parse_reason = |s: &str| match s {
            "user" => crate::QuitReason::User,
            "session_end" | "session-end" => crate::QuitReason::SessionEnd,
            "unknown" => crate::QuitReason::Unknown,
            other => die(&format!("unknown quit_request reason {other:?}; expected user, session_end, or unknown")),
        };
        if qr.as_bool() == Some(true) {
            let reason = e["reason"].as_str().map(parse_reason);
            out.push(Ev::at(t, Kind::QuitRequest(reason)));
            return true;
        }
        if let Some(s) = qr.as_str() {
            out.push(Ev::at(t, Kind::QuitRequest(Some(parse_reason(s)))));
            return true;
        }
    }
    if let Some(url) = e["open_url"].as_str() {
        out.push(Ev::at(t, Kind::OpenUrl(url.into())));
        return true;
    }
    if let Some(files) = e.get("open_files") {
        let paths: Vec<std::path::PathBuf> = files.as_array()
            .unwrap_or_else(|| die("open_files needs an array of path strings, like [\"a.txt\"]"))
            .iter()
            .map(|p| p.as_str().unwrap_or_else(|| die("open_files entries must be strings")).into())
            .collect();
        out.push(Ev::at(t, Kind::OpenFiles(paths)));
        return true;
    }
    false
}

/// Physical chords, single modifier keys, held modifiers and shortcut chords. Whether `e` was one
/// of them.
fn parse_key(e: &Value, t: f64, out: &mut Vec<Ev>) -> bool {
    if let Some(chord) = e["physical"].as_str() {
        let chord: crate::Shortcut = chord.parse().unwrap_or_else(|e: crate::ShortcutError| die(&e.to_string()));
        let repeat = e["repeat"].as_bool().unwrap_or(false);
        for pressed in [true, false] {
            out.push(Ev::at(t, Kind::Physical(crate::PhysicalInput::Key {
                key: chord.physical_key(), mods: chord.modifiers(), pressed, repeat: repeat && pressed, text: None, consumed_mods: Default::default(),
            })));
        }
        // Then the modifiers come up, as on a real keyboard, so nothing stays held.
        if chord.modifiers() != Mods::default() {
            out.push(Ev::at(t, Kind::Physical(crate::PhysicalInput::Modifiers(Mods::default()))));
        }
        return true;
    }
    // `{"modifier": "ShiftRight", "down": true, "mods": "ctrl+shift"}`: one modifier key going
    // down or up on its own, with the flags after it (Ctrl+Right Shift's direction chord).
    if let Some(name) = e["modifier"].as_str() {
        use crate::PhysicalKeyCode as Code;
        let key = match name {
            "ShiftLeft" => Code::ShiftLeft,
            "ShiftRight" => Code::ShiftRight,
            "ControlLeft" => Code::ControlLeft,
            "ControlRight" => Code::ControlRight,
            "AltLeft" => Code::AltLeft,
            "AltRight" => Code::AltRight,
            other => die(&format!("unknown modifier key {other:?}")),
        };
        let mut mods = Mods::default();
        for part in e["mods"].as_str().unwrap_or("").split('+').filter(|p| !p.is_empty()) {
            match part {
                "shift" => mods.shift = true,
                "ctrl" | "control" => { mods.ctrl = true; if !cfg!(target_os = "macos") { mods.cmd = true; } }
                "alt" => mods.alt = true,
                other => die(&format!("unknown modifier {other:?} in mods")),
            }
        }
        let pressed = e["down"].as_bool().unwrap_or(true);
        out.push(Ev::at(t, Kind::Physical(crate::PhysicalInput::Key { key, mods, pressed, repeat: false, text: None, consumed_mods: Default::default() })));
        out.push(Ev::at(t, Kind::Physical(crate::PhysicalInput::Modifiers(mods))));
        return true;
    }
    // `{"hold": "alt"}` holds modifiers down until `{"hold": ""}` lets them go, as the window
    // reports them (`App::on_modifiers`): an Alt-hold reveal.
    if let Some(held) = e["hold"].as_str() {
        let mut mods = Mods::default();
        for part in held.split('+').filter(|p| !p.is_empty()) {
            match part {
                "shift" => mods.shift = true,
                "ctrl" | "control" => mods.ctrl = true,
                "alt" | "option" => mods.alt = true,
                "super" | "logo" | "win" => mods.logo = true,
                "cmd" => mods.cmd = true,
                other => die(&format!("unknown modifier {other:?} in hold")),
            }
        }
        out.push(Ev::at(t, Kind::Physical(crate::PhysicalInput::Modifiers(mods))));
        return true;
    }
    if let Some(shortcut) = e["shortcut"].as_str() {
        let shortcut = shortcut.parse().unwrap_or_else(|e: crate::ShortcutError| die(&e.to_string()));
        out.push(Ev::at(t, Kind::Shortcut(shortcut)));
        return true;
    }
    false
}

/// `{"type": "shortcut", "chord": "cmd+space"}`. Whether `e` was one.
fn parse_shortcut(e: &Value, t: f64, out: &mut Vec<Ev>) -> bool {
    if e["type"] != "shortcut" {
        return false;
    }
    let chord = e["chord"].as_str().unwrap_or_else(|| die("a \"shortcut\" event needs a \"chord\", like \"cmd+space\""));
    let chord = chord.parse().unwrap_or_else(|e: crate::ShortcutError| die(&e.to_string()));
    out.push(Ev::at(t, Kind::Shortcut(chord)));
    true
}

/// The clipboard content a `{"paste": …}` names: a string, or the same fields as `paste_content`.
fn paste_event(e: &Value) -> crate::ClipboardContent {
    let spec = if e["paste"].is_string() {
        serde_json::json!({ "text": e["paste"] })
    } else {
        e["paste"].clone()
    };
    paste_content(&spec)
}

/// A pointer gesture at an element or a point: moves, presses, drags, typing, keys, wheel, magnify,
/// rotate, IME, scroll, resize, menu picks and file dialogs.
fn parse_pointer(e: &Value, t: f64, out: &mut Vec<Ev>) {
    let pos = if let Some(k) = e["key"].as_str() {
        Pos::Key(k.to_owned())
    } else if let (Some(x), Some(y)) = (e["x"].as_f64(), e["y"].as_f64()) {
        Pos::Xy(x as f32, y as f32)
    } else {
        Pos::Rel(0.0, 0.0)
    };
    if let (Pos::Key(key), Some(wait_s)) = (&pos, parse_wait_s(e.get("wait_s"))) {
        out.push(Ev::at(t, Kind::AwaitKey { key: key.clone(), wait_s }));
    }
    let ty = e["type"].as_str().unwrap_or("tap");
    // `"button": "middle"` (or "back", "forward", "secondary") presses with another button.
    let button = match e["button"].as_str().unwrap_or("primary") {
        "primary" => crate::PointerButton::Primary,
        "secondary" => crate::PointerButton::Secondary,
        "middle" => crate::PointerButton::Middle,
        "back" => crate::PointerButton::Back,
        "forward" => crate::PointerButton::Forward,
        other => die(&format!("unknown button {other}")),
    };
    let (down, up) = match button {
        crate::PointerButton::Primary => (Kind::Down, Kind::Up),
        crate::PointerButton::Secondary => (Kind::SecondaryDown, Kind::SecondaryUp),
        b => (Kind::ButtonDown(b), Kind::ButtonUp(b)),
    };
    // A gesture at an element or point moves the pointer there first.
    let gesture_at = |out: &mut Vec<Ev>, pos: &Pos| if !matches!(pos, Pos::Rel(..)) { out.push(Ev { t, kind: Kind::Move, pos: pos.clone() }) };
    match ty {
        "move" => out.push(Ev { t, kind: Kind::Move, pos }),
        "down" => {
            out.push(Ev { t, kind: Kind::Move, pos: pos.clone() });
            out.push(Ev { t, kind: down, pos });
        }
        "up" => out.push(Ev { t, kind: up, pos }),
        "secondary-down" => out.push(Ev { t, kind: Kind::SecondaryDown, pos }),
        "secondary-up" => out.push(Ev { t, kind: Kind::SecondaryUp, pos }),
        "secondary-click" => {
            out.push(Ev { t, kind: Kind::SecondaryDown, pos: pos.clone() });
            out.push(Ev { t: t + script_secs(e, "hold", 0.08), kind: Kind::SecondaryUp, pos });
        }
        "tap" | "click" => {
            out.push(Ev { t, kind: Kind::Move, pos: pos.clone() });
            out.push(Ev { t, kind: down, pos });
            out.push(Ev { t: t + script_secs(e, "hold", 0.08), kind: up, pos: Pos::Rel(0.0, 0.0) });
        }
        "double-click" | "double-tap" | "triple-click" => {
            // Two (three) presses `gap` apart (default 0.15 s), inside the default double-click interval.
            let hold = script_secs(e, "hold", 0.06);
            let gap = script_secs(e, "gap", 0.15).max(hold + 0.01);
            let presses = if ty == "triple-click" { 3 } else { 2 };
            for start in (0..presses).map(|k| t + gap * k as f64) {
                out.push(Ev { t: start, kind: Kind::Move, pos: pos.clone() });
                out.push(Ev { t: start, kind: Kind::Down, pos: pos.clone() });
                out.push(Ev { t: start + hold, kind: Kind::Up, pos: Pos::Rel(0.0, 0.0) });
            }
        }
        "drag" => {
            let (dur, steps) = eased_input::gesture_steps(e["dur"].as_f64().unwrap_or(0.3), "drag")
                .unwrap_or_else(|why| die(&why));
            let to = match e.get("to") {
                Some(v) if !v.is_null() => {
                    if e.get("dx").is_some_and(|v| !v.is_null()) || e.get("dy").is_some_and(|v| !v.is_null()) {
                        die("drag takes either \"to\" or \"dx\"/\"dy\", not both");
                    }
                    let key = v.as_str().filter(|s| !s.is_empty())
                        .unwrap_or_else(|| die("drag \"to\" must be a non-empty element key"));
                    Some(key.to_owned())
                }
                _ => None,
            };
            let dx = e["dx"].as_f64().unwrap_or(0.0) as f32;
            let dy = e["dy"].as_f64().unwrap_or(0.0) as f32;
            out.push(Ev { t, kind: Kind::Move, pos: pos.clone() });
            out.push(Ev { t, kind: down, pos });
            for s in 1..=steps {
                let f = s as f32 / steps as f32;
                // Ease in-out so the hand starts and stops gently.
                let f = f * f * (3.0 - 2.0 * f);
                let step_pos = match &to {
                    Some(key) => Pos::Toward(key.clone(), f),
                    None => Pos::Rel(dx * f, dy * f),
                };
                out.push(Ev {
                    t: t + dur * s as f64 / steps as f64,
                    kind: Kind::Move,
                    pos: step_pos,
                });
            }
            let end_pos = match to {
                Some(key) => Pos::Toward(key, 1.0),
                None => Pos::Rel(dx, dy),
            };
            out.push(Ev { t: t + dur + 0.02, kind: up, pos: end_pos });
        }
        "type" => {
            let text = e["text"].as_str().unwrap_or("");
            let every = script_secs(e, "every", 0.035);
            for (k, c) in text.chars().enumerate() {
                let ev = KeyEvent { key: Key::Text(c.to_string()), mods: Mods::default() };
                out.push(Ev { t: t + every * k as f64, kind: Kind::Key(ev, false), pos: Pos::Rel(0.0, 0.0) });
            }
        }
        "key" | "key-up" => {
            let name = e["name"].as_str().unwrap_or("");
            let mods = script_mods(e);
            let key = if mods.cmd && name.len() == 1 {
                Key::Command(name.chars().next().unwrap().to_ascii_lowercase())
            } else {
                key_named(name).unwrap_or_else(|| die(&format!("unknown key {name}")))
            };
            let repeat = e["repeat"].as_bool().unwrap_or(false);
            // `"code"` names a press's physical key (`"7"` for `⌘⇧7`), with a `Tx::key_base`; it comes back up straight after.
            if let Some(code) = e["code"].as_str() {
                let code = code.parse::<crate::Shortcut>().unwrap_or_else(|e| die(&e.to_string())).physical_key();
                let base = script_key_base(e, name, mods);
                let press = |pressed| crate::PhysicalInput::Key { key: code, mods, pressed, repeat: repeat && pressed, text: None, consumed_mods: Default::default() };
                if ty == "key-up" {
                    out.push(Ev::at(t, Kind::PhysicalKey(press(false), KeyEvent { key, mods }, base)));
                } else {
                    out.push(Ev::at(t, Kind::PhysicalKey(press(true), KeyEvent { key, mods }, base)));
                    out.push(Ev::at(t, Kind::Physical(press(false))));
                }
                return;
            }
            let kind = if ty == "key-up" { Kind::KeyUp(KeyEvent { key, mods }) } else { Kind::Key(KeyEvent { key, mods }, repeat) };
            out.push(Ev::at(t, kind));
        }
        "wheel" => {
            // One delta, unlike "scroll"'s eased swipe, with modifiers and a phase.
            let d = |k: &str| e[k].as_f64().unwrap_or(0.0) as f32;
            gesture_at(out, &pos);
            let ev = crate::WheelEvent::new(d("dx"), d("dy")).mods(script_mods(e)).phase(script_phase(e))
                .precise(e["precise"].as_bool().unwrap_or(true)).notch(e["notch"].as_bool().unwrap_or(false));
            out.push(Ev { t, kind: Kind::WheelEvent(ev), pos });
        }
        "magnify" => {
            gesture_at(out, &pos);
            let ev = crate::MagnifyEvent::new(e["delta"].as_f64().unwrap_or(0.0) as f32).phase(script_phase(e));
            out.push(Ev { t, kind: Kind::Magnify(ev), pos });
        }
        "rotate" => {
            gesture_at(out, &pos);
            let ev = crate::RotateEvent::new(e["degrees"].as_f64().unwrap_or(0.0) as f32).phase(script_phase(e));
            out.push(Ev { t, kind: Kind::Rotate(ev), pos });
        }
        "smart-magnify" => {
            gesture_at(out, &pos);
            out.push(Ev { t, kind: Kind::SmartMagnify, pos });
        }
        "paste" => out.push(Ev::at(t, Kind::Paste(paste_content(e)))),
        // What an input method composes (`preedit`, its caret or selection as a byte range in
        // `cursor`), commits, or takes back to convert again (`select`, a byte range of the
        // field's text), as the platform's IME hands it to the focused field or caret.
        "ime" => {
            let ime = match (e["commit"].as_str(), e["preedit"].as_str()) {
                _ if e["select"].is_array() => {
                    let at = |i: usize| e["select"][i].as_u64().unwrap_or(0) as usize;
                    crate::Ime::Select(at(0)..at(1))
                }
                (Some(text), _) => crate::Ime::Commit(text.to_owned()),
                (None, Some(text)) => {
                    let at = |i: usize| e["cursor"][i].as_u64().map(|n| n as usize);
                    // `clauses`: `[[start, end], [start, end, true]]`, byte ranges, `true` for the one being converted.
                    let clauses = e["clauses"].as_array().into_iter().flatten().filter_map(|c| {
                        let (a, b) = (c[0].as_u64()? as usize, c[1].as_u64()? as usize);
                        let clause = crate::Clause::new(a..b);
                        Some(if c[2].as_bool() == Some(true) { clause.target() } else { clause })
                    }).collect();
                    crate::Ime::Preedit(text.to_owned(), at(0).zip(at(1)), clauses)
                }
                (None, None) => die("an ime event needs a \"commit\", a \"preedit\" (\"\" ends a composition) or a \"select\""),
            };
            out.push(Ev::at(t, Kind::Ime(ime)));
        }
        "scroll" => eased_input::swipe(out, e, t, pos),
        "resize" => eased_input::resize(out, e, t),
        "pointer-motion" => {
            let dx = e["dx"].as_f64().unwrap_or(0.0) as f32;
            let dy = e["dy"].as_f64().unwrap_or(0.0) as f32;
            out.push(Ev::at(t, Kind::PointerMotion(dx, dy)));
        }
        "fling" => {
            let v = |k: &str| e[k].as_f64().unwrap_or(0.0) as f32;
            out.push(Ev { t, kind: Kind::Fling(v("vx"), v("v")), pos });
        }
        "menu-pick" => {
            let id = e["id"].as_str().unwrap_or_else(|| die("menu-pick needs an \"id\""));
            out.push(Ev::at(t, Kind::PopupMenu(Some(id.into()))));
        }
        "menu-cancel" => out.push(Ev::at(t, Kind::PopupMenu(None))),
        "file-dialog" => match (e.get("path"), e.get("paths")) {
            (Some(_), Some(_)) => die("file-dialog takes either \"path\" or \"paths\", not both"),
            (Some(p), None) => {
                let path = p.as_str().unwrap_or_else(|| die("file-dialog \"path\" must be a string"));
                out.push(Ev::at(t, Kind::FileDialog(Some(path.into()))));
            }
            (None, Some(ps)) => {
                let paths: Vec<std::path::PathBuf> = ps.as_array()
                    .unwrap_or_else(|| die("file-dialog \"paths\" must be an array of strings"))
                    .iter()
                    .map(|p| p.as_str().unwrap_or_else(|| die("file-dialog \"paths\" entries must be strings")).into())
                    .collect();
                out.push(Ev::at(t, Kind::FileDialogFiles(paths)));
            }
            (None, None) => die("file-dialog needs a \"path\" or \"paths\" (file-dialog-cancel cancels)"),
        }
        "file-dialog-cancel" => out.push(Ev::at(t, Kind::FileDialog(None))),
        "mark" => {
            let name = e["name"].as_str().filter(|n| !n.is_empty()).unwrap_or_else(|| die("a mark needs a \"name\""));
            out.push(Ev { t, kind: Kind::Mark(name.to_owned()), pos });
        }
        other => die(&format!("unknown event type {other}")),
    }
}

pub(crate) fn parse_files(e: &Value, t: f64, out: &mut Vec<Ev>) -> bool {
    let (spec, drop) = match (e.get("drag_files"), e.get("drop_files")) {
        (Some(spec), _) => (spec, false),
        (None, Some(spec)) => (spec, true),
        (None, None) => return false,
    };
    if !drop && spec == "leave" {
        out.push(Ev::at(t, Kind::Files(FileStep::Leave)));
        return true;
    }
    let name = if drop { "drop_files" } else { "drag_files" };
    let paths: Vec<std::path::PathBuf> = spec["paths"].as_array()
        .unwrap_or_else(|| die(&format!("{name} needs \"paths\": [\"a file\", …]")))
        .iter().map(|p| p.as_str().unwrap_or_else(|| die(&format!("{name}: paths are strings"))).into()).collect();
    let pos = match (spec["at"].as_array(), spec["key"].as_str()) {
        (Some(at), _) if at.len() == 2 && at.iter().all(Value::is_number) =>
            Pos::Xy(at[0].as_f64().unwrap_or(0.0) as f32, at[1].as_f64().unwrap_or(0.0) as f32),
        (None, Some(key)) => Pos::Key(key.to_owned()),
        _ => die(&format!("{name} needs \"at\": [x, y] or \"key\"")),
    };
    if let (Pos::Key(key), Some(wait_s)) = (&pos, parse_wait_s(e.get("wait_s").or_else(|| spec.get("wait_s")))) {
        out.push(Ev::at(t, Kind::AwaitKey { key: key.clone(), wait_s }));
    }
    out.push(Ev { t, kind: Kind::Files(FileStep::Hover(paths.clone())), pos: pos.clone() });
    if drop {
        let hover = script_secs(spec, "hover", 0.0);
        out.push(Ev { t: t + hover, kind: Kind::Files(FileStep::Drop(paths)), pos });
    }
    true
}

/// `at` plus `secs`, or why a script cannot wait that long: a wait is held to a duration and a
/// deadline the clock can hold, so a parsed finite number such as 1e300 reports instead of
/// panicking in the conversion.
pub(super) fn wait_until(at: crate::time::Instant, secs: f64) -> Result<crate::time::Instant, String> {
    std::time::Duration::try_from_secs_f64(secs.max(0.0))
        .ok().and_then(|wait| at.checked_add(wait))
        .ok_or_else(|| format!("wait_s {secs} s is beyond what this clock can wait"))
}

/// A script field holding seconds: finite, not negative and no longer than MAX_SCRIPT_SECS,
/// or a message naming the field. A 1e300 would otherwise become an event time no clock can
/// hold and no run can reach.
fn script_secs(v: &Value, key: &str, default: f64) -> f64 {
    let secs = v[key].as_f64().unwrap_or(default);
    if !(secs.is_finite() && (0.0..=MAX_SCRIPT_SECS).contains(&secs)) {
        die(&format!("a script's \"{key}\" must be between 0 and {MAX_SCRIPT_SECS} seconds: {secs}"));
    }
    secs
}

fn parse_wait_s(v: Option<&Value>) -> Option<f64> {
    let v = v.filter(|v| !v.is_null())?;
    let wait_s = v.as_f64().filter(|w| w.is_finite() && (0.0..=MAX_SCRIPT_SECS).contains(w))
        .unwrap_or_else(|| die(&format!("wait_s must be between 0 and {MAX_SCRIPT_SECS} seconds")));
    (wait_s > 0.0).then_some(wait_s)
}
