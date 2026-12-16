//! Web accessibility mirror name/description cascade (delegating to [`crate::a11y::node`]),
//! ARIA state/relation resolution, and shared [`A11yItem`] metadata stamping.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::borrow::Cow;

use super::super::{A11yItem, MirrorAria, anchor_id};
use crate::a11y::{node as a11y_node, roles};
use crate::runtime::RuntimeCore;

impl RuntimeCore {
    fn mirror_in_secure_subtree(&self, i: usize) -> bool {
        std::iter::successors(Some(i), |&j| self.tree.nodes[j].parent())
            .any(|j| self.tree.nodes[j].is_secure())
    }

    /// Node `i`'s name in the mirror, as the native tree names it: its label, else the words of
    /// the element `El::labelled_by` names.
    pub(super) fn mirror_name(&self, i: usize) -> Option<String> {
        a11y_node::acc_author_name(&self.tree.nodes[i], |k| {
            self.a11y_keyed(i, k).map(|j| self.a11y_words(j))
        })
        .map(Cow::into_owned)
    }

    /// Node `i`'s name in the mirror (explicit `mirror_name`, else `content_name`, else
    /// non-blank non-truncation tooltip `El::help`), paired with whether `El::help` supplied it.
    pub(in super::super) fn mirror_name_with_help(
        &self, i: usize, content_name: Option<String>,
    ) -> (Option<String>, bool) {
        let (name, help_as_name) = a11y_node::resolve_acc_name(
            self.semantic_view(), i, self.mirror_name(i).map(Cow::Owned), content_name.map(Cow::Owned),
        );
        (name.map(Cow::into_owned), help_as_name)
    }

    /// Node `i`'s description in the mirror: `El::description`, else the words of the element
    /// `El::described_by` names, else its tooltip (`El::help`) unless it already supplied the
    /// name, repeats that name, or is truncation-only while not cut.
    pub(in super::super) fn mirror_description(
        &self, i: usize, name: Option<&str>, help_as_name: bool,
    ) -> String {
        a11y_node::resolve_acc_description(
            &self.tree.nodes[i],
            name,
            help_as_name,
            |k| self.a11y_keyed(i, k).map(|j| self.a11y_words(j)),
            |n| self.a11y_help_description(i, n),
            true,
        )
        .map(Cow::into_owned)
        .unwrap_or_default()
    }

    /// Stamps common accessible metadata (`description`, `text`, `disabled`, `busy`, `aria`,
    /// `test_id`) onto `item`. Pass `Some(aria)` when already computed to avoid recomputing.
    pub(super) fn stamp_mirror_item(
        &self,
        item: &mut A11yItem,
        i: usize,
        label: String,
        help_as_name: bool,
        disabled: bool,
        busy: bool,
        test_id: Option<String>,
        aria: Option<MirrorAria>,
    ) {
        item.description = self.mirror_description(i, (!label.is_empty()).then_some(label.as_str()), help_as_name);
        item.text = label;
        item.disabled = disabled;
        item.busy = busy;
        item.aria = aria.unwrap_or_else(|| self.mirror_aria(i));
        item.test_id = test_id;
    }

    /// Node `i`'s explicit value (`El::a11y_value`) for the web mirror and focus proxy, omitted
    /// for secure nodes (or descendants of secure containers) and empty values.
    pub(in super::super) fn mirror_value(&self, i: usize) -> Option<&str> {
        if self.mirror_in_secure_subtree(i) { return None; }
        self.tree.nodes[i].a11y.more.as_ref().and_then(|m| m.value.as_deref()).filter(|s| !s.is_empty())
    }

    pub(super) fn mirror_node_id(&self, j: usize) -> Option<String> {
        let n = self.tree.nodes.get(j)?;
        let key = n.key.as_deref()?;
        let base = anchor_id(Some(key))?;
        if !self.tree.has_portal || self.enclosing_portal_owner_index(j).is_none() {
            return Some(base);
        }
        let collides = self.tree.nodes.iter().enumerate().any(|(k, other)| {
            k != j && !self.subtree_exiting(k) && !other.is_moved_stub() && other.key.as_deref() == Some(key)
        });
        Some(if collides { format!("{base}--p{}", n.id.0) } else { base })
    }

    fn mirror_related_id(&self, i: usize, key: Option<&str>) -> Option<String> {
        self.mirror_node_id(self.a11y_related_target(i, key?)?)
    }

    /// 1-based `(position, optional_size)` for a mirrored ordered-set item or focus proxy:
    /// explicit `El::position_in_set` wins over the enclosing virtual list's position.
    /// `None` size maps to `aria-setsize="-1"` in `bridge.js`.
    pub(in super::super) fn mirror_set_pos(&self, i: usize) -> Option<(usize, Option<usize>)> {
        let n = &self.tree.nodes[i];
        let role = self.a11y_role(i)?;
        let parent_role = std::iter::successors(n.parent(), |&p| self.tree.nodes[p].parent())
            .find_map(|p| self.a11y_role(p))
            .unwrap_or(crate::a11y::Role::Window);
        if !roles::ordered_set_item_in(role, parent_role) { return None; }
        n.a11y.more.as_ref().and_then(|m| m.set)
            .map(|(pos, size)| (pos, Some(size)))
            .or_else(|| {
                let (pos, size, _) = self.a11y_virtual_set_pos(i, parent_role)?;
                Some((pos, size))
            })
    }

    pub(in super::super) fn mirror_aria(&self, i: usize) -> MirrorAria {
        let n = &self.tree.nodes[i];
        let secure = self.mirror_in_secure_subtree(i);
        let mut aria = MirrorAria::default();
        if let Some(m) = n.a11y.more.as_deref() {
            aria.set_multiselectable(m.multiselectable());
            aria.set_required(m.required());
            aria.set_read_only(m.read_only());
            aria.set_invalid(m.invalid());
            aria.sorted = m.sorted;
            aria.role_description = self.a11y_role_description(i).map(str::to_owned);
            aria.shortcut = m.shortcut.as_deref().and_then(normalize_aria_keyshortcuts);
            aria.current = m.current;
            // Password inputs are exposed strictly as secure textboxes, never as comboboxes with
            // popup/autocomplete/controls relations (matching HTML <input type="password">).
            if !secure {
                aria.has_popup = m.has_popup;
                aria.orientation = m.orientation;
                aria.auto_complete = m.auto_complete;
                aria.controls = self.mirror_related_id(i, m.controls.as_deref());
                aria.owns = self.mirror_related_id(i, m.owns.as_deref());
            }
            aria.row_count = m.row_count;
            aria.column_count = m.column_count;
            aria.row_index = m.row_index;
            aria.column_index = m.column_index;
            aria.row_span = m.row_span.filter(|r| r.get() > 1);
            aria.column_span = m.column_span.filter(|c| c.get() > 1);
            if n.role() == "list" { aria.list_start = m.list_start.filter(|&s| s != 1); }
        }
        // Use non-reparenting `aria-controls` (space-separated unique IDs) in the HTML mirror so
        // browsers do not reparent mirrored DOM nodes or collide duplicate portal keys.
        if !secure && n.owns_portal() {
            let mut tokens: Vec<String> = aria.controls.take()
                .map(|s| s.split_whitespace().map(str::to_owned).collect())
                .unwrap_or_default();
            for j in self.a11y_portal_owned(i) {
                if let Some(id) = self.mirror_node_id(j) && !tokens.iter().any(|t| t == &id) {
                    tokens.push(id);
                }
            }
            if !tokens.is_empty() { aria.controls = Some(tokens.join(" ")); }
        }
        if let Some(inp) = n.input.as_deref() {
            aria.set_multiline(!inp.single_line && !secure);
            if inp.access.is_none() || self.is_node_read_only(i) {
                aria.set_read_only(true);
            }
            if !inp.placeholder.is_empty() { aria.placeholder = Some(inp.placeholder.clone()); }
        }
        aria
    }
}

fn mac_modifier_glyph(c: char) -> Option<&'static str> {
    match c {
        '⌘' => Some("Meta"),
        '⌥' => Some("Alt"),
        '⇧' => Some("Shift"),
        '⌃' => Some("Control"),
        _ => None,
    }
}

fn normalize_key_token(tok: &str) -> &str {
    match tok {
        "⎋" => return "Escape",
        "⏎" | "↩" | "↵" | "⌤" => return "Enter",
        "⌫" => return "Backspace",
        "⌦" => return "Delete",
        "⇥" => return "Tab",
        "␣" => return "Space",
        "↑" => return "ArrowUp",
        "↓" => return "ArrowDown",
        "←" => return "ArrowLeft",
        "→" => return "ArrowRight",
        "⇞" => return "PageUp",
        "⇟" => return "PageDown",
        "↖" => return "Home",
        "↘" => return "End",
        _ => {}
    }
    if tok.len() <= 10 && tok.is_ascii() {
        let mut buf = [0u8; 10];
        for (dst, &b) in buf.iter_mut().zip(tok.as_bytes()) {
            *dst = b.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..tok.len()]) {
            return match lower {
                "ctrl" | "control" => "Control",
                "cmd" | "command" | "meta" | "super" => "Meta",
                "alt" | "opt" | "option" => "Alt",
                "shift" => "Shift",
                "esc" | "escape" => "Escape",
                "return" | "enter" => "Enter",
                "backspace" => "Backspace",
                "del" | "delete" => "Delete",
                "tab" => "Tab",
                "space" | "spacebar" => "Space",
                "ins" | "insert" => "Insert",
                "home" => "Home",
                "end" => "End",
                "pgup" | "pageup" => "PageUp",
                "pgdn" | "pagedown" => "PageDown",
                "up" | "arrowup" => "ArrowUp",
                "down" | "arrowdown" => "ArrowDown",
                "left" | "arrowleft" => "ArrowLeft",
                "right" | "arrowright" => "ArrowRight",
                _ => tok,
            };
        }
    }
    tok
}

fn split_chord_parts(chord: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = chord;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('+') {
            parts.push("+");
            rest = after.strip_prefix('+').unwrap_or(after);
            continue;
        }
        match rest.find('+') {
            Some(idx) => {
                let head = &rest[..idx];
                let tail = &rest[idx + 1..];
                parts.push(head);
                if tail.is_empty() {
                    parts.push("+");
                    break;
                }
                rest = tail;
            }
            None => {
                parts.push(rest);
                break;
            }
        }
    }
    parts
}

/// Normalizes platform shortcut hints (`"Ctrl+S"`, `"⌘S"`, `"⇧⌘K"`, `"Opt+Return"`) into
/// WAI-ARIA `aria-keyshortcuts` tokens (`"Control+S"`, `"Meta+S"`, `"Shift+Meta+K"`,
/// `"Alt+Enter"`). Returns `None` for blank input.
pub(crate) fn normalize_aria_keyshortcuts(raw: &str) -> Option<String> {
    let words: Vec<&str> = raw.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }
    let mut chords: Vec<String> = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        let mut chord = words[i].to_owned();
        while i + 2 < words.len() && words[i + 1] == "+" {
            chord.push('+');
            chord.push_str(words[i + 2]);
            i += 2;
        }
        chords.push(chord);
        i += 1;
    }

    let mut out = String::with_capacity(raw.len());
    for chord in &chords {
        let mut tokens: Vec<&str> = Vec::new();
        for part in split_chord_parts(chord) {
            let mut rem = part;
            while let Some(c) = rem.chars().next() {
                if let Some(mod_name) = mac_modifier_glyph(c) {
                    tokens.push(mod_name);
                    rem = &rem[c.len_utf8()..];
                } else {
                    break;
                }
            }
            if !rem.is_empty() {
                tokens.push(normalize_key_token(rem));
            }
        }
        if tokens.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        for (idx, tok) in tokens.iter().enumerate() {
            if idx > 0 {
                out.push('+');
            }
            out.push_str(tok);
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::normalize_aria_keyshortcuts;

    #[test]
    fn normalizes_modifiers_named_keys_and_compact_mac_glyphs() {
        assert_eq!(normalize_aria_keyshortcuts(""), None);
        assert_eq!(normalize_aria_keyshortcuts("   \t\n "), None);

        // Modifier spellings (case-insensitive)
        assert_eq!(normalize_aria_keyshortcuts("Ctrl+S").as_deref(), Some("Control+S"));
        assert_eq!(normalize_aria_keyshortcuts("ctrl+shift+p").as_deref(), Some("Control+Shift+p"));
        assert_eq!(normalize_aria_keyshortcuts("Cmd+S").as_deref(), Some("Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("Command+S").as_deref(), Some("Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("Meta+S").as_deref(), Some("Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("Super+S").as_deref(), Some("Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("Opt+A").as_deref(), Some("Alt+A"));
        assert_eq!(normalize_aria_keyshortcuts("Option+A").as_deref(), Some("Alt+A"));
        assert_eq!(normalize_aria_keyshortcuts("⌥+A").as_deref(), Some("Alt+A"));
        assert_eq!(normalize_aria_keyshortcuts("⇧+Tab").as_deref(), Some("Shift+Tab"));

        // Named keys and glyphs
        assert_eq!(normalize_aria_keyshortcuts("Esc").as_deref(), Some("Escape"));
        assert_eq!(normalize_aria_keyshortcuts("⎋").as_deref(), Some("Escape"));
        assert_eq!(normalize_aria_keyshortcuts("⏎").as_deref(), Some("Enter"));
        assert_eq!(normalize_aria_keyshortcuts("↩").as_deref(), Some("Enter"));
        assert_eq!(normalize_aria_keyshortcuts("Return").as_deref(), Some("Enter"));
        assert_eq!(normalize_aria_keyshortcuts("⌫").as_deref(), Some("Backspace"));
        assert_eq!(normalize_aria_keyshortcuts("Ctrl+Del").as_deref(), Some("Control+Delete"));
        assert_eq!(normalize_aria_keyshortcuts("Opt+Space").as_deref(), Some("Alt+Space"));

        // Compact Mac glyph chords
        assert_eq!(normalize_aria_keyshortcuts("⌘S").as_deref(), Some("Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("⇧⌘K").as_deref(), Some("Shift+Meta+K"));
        assert_eq!(normalize_aria_keyshortcuts("⌃⌥⇧⌘P").as_deref(), Some("Control+Alt+Shift+Meta+P"));
        assert_eq!(normalize_aria_keyshortcuts("⇧⌘⏎").as_deref(), Some("Shift+Meta+Enter"));
        assert_eq!(normalize_aria_keyshortcuts("⌘⌫").as_deref(), Some("Meta+Backspace"));
        assert_eq!(normalize_aria_keyshortcuts("⌥⎋").as_deref(), Some("Alt+Escape"));
        assert_eq!(normalize_aria_keyshortcuts("⌘F12").as_deref(), Some("Meta+F12"));

        // Spaced separators, multi-shortcut lists, and literal '+' key
        assert_eq!(normalize_aria_keyshortcuts("Ctrl + Shift + K").as_deref(), Some("Control+Shift+K"));
        assert_eq!(normalize_aria_keyshortcuts("⌘ + S").as_deref(), Some("Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("Ctrl+S Meta+S").as_deref(), Some("Control+S Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("⌘K ⌘S").as_deref(), Some("Meta+K Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("Ctrl++").as_deref(), Some("Control++"));
        assert_eq!(normalize_aria_keyshortcuts("⌘+").as_deref(), Some("Meta++"));
        assert_eq!(normalize_aria_keyshortcuts("Ctrl + +").as_deref(), Some("Control++"));
        assert_eq!(normalize_aria_keyshortcuts("+").as_deref(), Some("+"));

        // Already-canonical WAI-ARIA tokens are preserved unchanged
        assert_eq!(
            normalize_aria_keyshortcuts("Control+Alt+Meta+Shift+S").as_deref(),
            Some("Control+Alt+Meta+Shift+S"),
        );
    }
}
