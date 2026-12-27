//! Linux native message dialogs via `zenity` with `kdialog` fallback.
//!
//! Pure display-environment checks, command-line builders, and output/exit-code parsers live
//! outside `#[cfg(target_os = "linux")]` so they run in unit tests on every platform.

use super::{
    MessageDialog, MessageKind, MessageResult, combined_body, resolve_cancel_button_index,
    resolve_default_button_index,
};

/// Returns `true` when a graphical Linux session (`DISPLAY` or `WAYLAND_DISPLAY`) is present.
#[doc(hidden)] pub fn has_display_env(display: Option<&str>, wayland_display: Option<&str>) -> bool {
    display.is_some_and(|v| !v.is_empty()) || wayland_display.is_some_and(|v| !v.is_empty())
}

/// Niche-packed `u32` button index (`val + 1`) so `Option<ButtonIx>` occupies 4 bytes
/// instead of 16 bytes on 64-bit targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
#[doc(hidden)] pub struct ButtonIx(std::num::NonZeroU32);

impl ButtonIx {
    const ZERO: Self = Self(std::num::NonZeroU32::MIN);

    #[inline]
    fn from_usize(v: usize) -> Option<Self> {
        u32::try_from(v)
            .ok()
            .and_then(|n| n.checked_add(1))
            .and_then(std::num::NonZeroU32::new)
            .map(Self)
    }

    #[inline]
    const fn get(self) -> usize {
        (self.0.get() - 1) as usize
    }
}

/// Argument list and response mapping for a `zenity` invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ZenityPlan {
    pub args: Vec<String>,
    pub extra_buttons: Vec<(String, usize)>,
    pub ok_idx: ButtonIx,
    pub cancel_idx: Option<ButtonIx>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ZenityPlan>() <= 56);

/// Builds a `zenity` command plan for `dialog`.
///
/// Uses `--no-markup` so arbitrary error text containing `<` or `&` is displayed literally and
/// never rejected as invalid Pango markup.
#[doc(hidden)] pub fn build_zenity_plan(dialog: &MessageDialog) -> ZenityPlan {
    let buttons = dialog.effective_buttons();
    let default_idx = resolve_default_button_index(&buttons).unwrap_or(0);
    let cancel_idx = resolve_cancel_button_index(&buttons);
    let body = combined_body(dialog.message_text(), dialog.detail_text());

    let mut args = Vec::with_capacity(buttons.len() + 4);
    let (ok_idx, mapped_cancel, extra_buttons) = if buttons.len() == 1 {
        let mode = match dialog.message_kind() {
            MessageKind::Info => "--info",
            MessageKind::Warning => "--warning",
            MessageKind::Error => "--error",
        };
        args.push(mode.into());
        args.push(["--ok-label=", buttons[0].label()].concat());
        (
            ButtonIx::ZERO,
            cancel_idx.and_then(ButtonIx::from_usize),
            Vec::new(),
        )
    } else {
        args.push("--question".into());
        let ok_i = if cancel_idx == Some(default_idx) {
            (0..buttons.len())
                .find(|&i| Some(i) != cancel_idx)
                .unwrap_or(0)
        } else {
            default_idx
        };
        let cancel_i = cancel_idx
            .filter(|&c| c != ok_i)
            .unwrap_or_else(|| (0..buttons.len()).find(|&i| i != ok_i).unwrap_or(1));

        args.push(["--ok-label=", buttons[ok_i].label()].concat());
        args.push(["--cancel-label=", buttons[cancel_i].label()].concat());

        let mut extras = Vec::new();
        for (i, btn) in buttons.iter().enumerate() {
            if i != ok_i && i != cancel_i {
                args.push(["--extra-button=", btn.label()].concat());
                extras.push((btn.label().to_owned(), i));
            }
        }
        (
            ButtonIx::from_usize(ok_i).unwrap_or(ButtonIx::ZERO),
            ButtonIx::from_usize(cancel_i),
            extras,
        )
    };

    if !dialog.title_text().is_empty() {
        args.push(["--title=", dialog.title_text()].concat());
    }
    args.push(["--text=", body.as_str()].concat());
    args.push("--no-markup".into());

    ZenityPlan {
        args,
        extra_buttons,
        ok_idx,
        cancel_idx: mapped_cancel,
    }
}

/// Maps a `zenity` process's exit code and stdout to a [`MessageResult`].
#[doc(hidden)] pub fn parse_zenity_output(
    exit_code: Option<i32>,
    stdout: &str,
    plan: &ZenityPlan,
) -> MessageResult {
    let trimmed = stdout.trim();
    if !trimmed.is_empty()
        && let Some((_, index)) = plan
            .extra_buttons
            .iter()
            .find(|(label, _)| label == trimmed)
    {
        return MessageResult::Clicked(*index);
    }
    match exit_code {
        Some(0) => MessageResult::Clicked(plan.ok_idx.get()),
        Some(1) => plan.cancel_idx.map_or(MessageResult::Dismissed, |i| {
            MessageResult::Clicked(i.get())
        }),
        _ => MessageResult::Dismissed,
    }
}

/// Argument list and response mapping for a `kdialog` fallback invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct KdialogPlan {
    pub args: Vec<String>,
    pub yes_idx: ButtonIx,
    pub no_idx: Option<ButtonIx>,
    pub cancel_idx: Option<ButtonIx>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<KdialogPlan>() <= 40);

/// Escapes plain text for `kdialog` message bodies so Qt's `Qt::AutoText` never interprets
/// untrusted markup (`<a href=...>`, `<img>`, `<b>`, etc.) as rich text.
///
/// Strips interior NUL bytes, escapes `&`, `<`, `>`, `"`, and `'`, and maps line breaks (`\r\n`,
/// `\n`, `\r`) to `<br>`. Whenever any escaping or line-break conversion occurs, wraps the result
/// in `<qt><div style="white-space:pre-wrap">...</div></qt>` so `Qt::mightBeRichText` parses the
/// entities and `<br>` breaks back into the original literal text without collapsing runs of
/// spaces or tabs in aligned/indented detail text (paths, stack traces).
#[doc(hidden)] pub fn escape_qt_html(s: &str) -> String {
    const WRAP_PREFIX: &str = "<qt><div style=\"white-space:pre-wrap\">";
    const WRAP_SUFFIX: &str = "</div></qt>";

    let mut out = String::with_capacity(s.len());
    let mut needs_qt_wrapper = false;
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '&' => {
                out.push_str("&amp;");
                needs_qt_wrapper = true;
            }
            '<' => {
                out.push_str("&lt;");
                needs_qt_wrapper = true;
            }
            '>' => {
                out.push_str("&gt;");
                needs_qt_wrapper = true;
            }
            '"' => {
                out.push_str("&quot;");
                needs_qt_wrapper = true;
            }
            '\'' => {
                out.push_str("&#39;");
                needs_qt_wrapper = true;
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("<br>");
                needs_qt_wrapper = true;
            }
            '\n' => {
                out.push_str("<br>");
                needs_qt_wrapper = true;
            }
            '\0' => {}
            other => out.push(other),
        }
    }
    if needs_qt_wrapper {
        let mut wrapped = String::with_capacity(out.len() + WRAP_PREFIX.len() + WRAP_SUFFIX.len());
        wrapped.push_str(WRAP_PREFIX);
        wrapped.push_str(&out);
        wrapped.push_str(WRAP_SUFFIX);
        wrapped
    } else {
        out
    }
}

/// Builds a `kdialog` command plan for `dialog`.
#[doc(hidden)] pub fn build_kdialog_plan(dialog: &MessageDialog) -> KdialogPlan {
    let buttons = dialog.effective_buttons();
    let cancel_idx = resolve_cancel_button_index(&buttons);
    let raw_body = combined_body(dialog.message_text(), dialog.detail_text());
    let body = escape_qt_html(&raw_body);
    let mut args = Vec::new();

    if !dialog.title_text().is_empty() {
        args.push("--title".into());
        args.push(dialog.title_text().to_owned());
    }

    let (yes_idx, no_idx, mapped_cancel) = match buttons.len() {
        0 | 1 => {
            let mode = match dialog.message_kind() {
                MessageKind::Info => "--msgbox",
                MessageKind::Warning => "--sorry",
                MessageKind::Error => "--error",
            };
            args.push(mode.into());
            args.push(body);
            args.push("--ok-label".into());
            args.push(buttons[0].label().to_owned());
            (
                ButtonIx::ZERO,
                None,
                cancel_idx.and_then(ButtonIx::from_usize),
            )
        }
        2 => {
            let mode = match dialog.message_kind() {
                MessageKind::Info => "--yesno",
                MessageKind::Warning | MessageKind::Error => "--warningyesno",
            };
            args.push(mode.into());
            args.push(body);
            args.push("--yes-label".into());
            args.push(buttons[0].label().to_owned());
            args.push("--no-label".into());
            args.push(buttons[1].label().to_owned());
            (ButtonIx::ZERO, ButtonIx::from_usize(1), None)
        }
        _ => {
            let mode = match dialog.message_kind() {
                MessageKind::Info => "--yesnocancel",
                MessageKind::Warning | MessageKind::Error => "--warningyesnocancel",
            };
            let c_idx = cancel_idx.unwrap_or(2);
            let (yes_i, no_i) = match c_idx {
                0 => (1, 2),
                1 => (0, 2),
                _ => (0, 1),
            };
            args.push(mode.into());
            args.push(body);
            args.push("--yes-label".into());
            args.push(buttons[yes_i].label().to_owned());
            args.push("--no-label".into());
            args.push(buttons[no_i].label().to_owned());
            args.push("--cancel-label".into());
            args.push(buttons[c_idx].label().to_owned());
            (
                ButtonIx::from_usize(yes_i).unwrap_or(ButtonIx::ZERO),
                ButtonIx::from_usize(no_i),
                ButtonIx::from_usize(c_idx),
            )
        }
    };

    KdialogPlan {
        args,
        yes_idx,
        no_idx,
        cancel_idx: mapped_cancel,
    }
}

/// Maps a `kdialog` process's exit code to a [`MessageResult`].
#[doc(hidden)] pub fn parse_kdialog_output(exit_code: Option<i32>, plan: &KdialogPlan) -> MessageResult {
    let map_ix = |ix: Option<ButtonIx>| {
        ix.map_or(MessageResult::Dismissed, |i| {
            MessageResult::Clicked(i.get())
        })
    };
    match exit_code {
        Some(0) => MessageResult::Clicked(plan.yes_idx.get()),
        Some(1) => map_ix(plan.no_idx),
        Some(2) => map_ix(plan.cancel_idx),
        _ => MessageResult::Dismissed,
    }
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub mod live {
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::OnceLock;

    use super::{
        build_kdialog_plan, build_zenity_plan, has_display_env, parse_kdialog_output,
        parse_zenity_output,
    };
    use crate::message_dialog::{MessageDialog, MessageResult};

    fn has_display() -> bool {
        static HAS_DISPLAY: OnceLock<bool> = OnceLock::new();
        *HAS_DISPLAY.get_or_init(|| {
            let display = rune_core::env::var("DISPLAY");
            let wayland = rune_core::env::var("WAYLAND_DISPLAY");
            has_display_env(display.as_deref(), wayland.as_deref())
        })
    }

    fn path_dirs() -> &'static [PathBuf] {
        static DIRS: OnceLock<Box<[PathBuf]>> = OnceLock::new();
        DIRS.get_or_init(|| {
            rune_core::env::var("PATH")
                .map(|path| {
                    std::env::split_paths(&path)
                        .collect::<Vec<_>>()
                        .into_boxed_slice()
                })
                .unwrap_or_default()
        })
    }

    fn program_in_path(name: &str) -> bool {
        path_dirs().iter().any(|dir| {
            let candidate = dir.join(name);
            is_executable(&candidate)
        })
    }

    fn is_executable(path: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
    }

    #[doc(hidden)] pub fn is_supported() -> bool {
        has_display() && (program_in_path("zenity") || program_in_path("kdialog"))
    }

    #[doc(hidden)] pub fn show(dialog: &MessageDialog) -> MessageResult {
        if !has_display() {
            return MessageResult::Unsupported;
        }

        let zenity_plan = build_zenity_plan(dialog);
        match Command::new("zenity").args(&zenity_plan.args).output() {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                return parse_zenity_output(output.status.code(), &stdout, &zenity_plan);
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => return MessageResult::Unsupported,
        }

        let kdialog_plan = build_kdialog_plan(dialog);
        match Command::new("kdialog").args(&kdialog_plan.args).output() {
            Ok(output) => parse_kdialog_output(output.status.code(), &kdialog_plan),
            Err(_) => MessageResult::Unsupported,
        }
    }
}
