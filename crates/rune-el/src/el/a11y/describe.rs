//! Attaching an accessible description onto a built control element (`El::append_control_description`).

use std::borrow::Cow;

use crate::El;
use crate::el::RoleTag;

impl El {
    /// Appends `text` to the accessible description of this control, joining onto any existing
    /// non-empty description with `". "` (or `" "` when it already ends with `.`, `!`, or `?`)
    /// and leaving identical text untouched.
    ///
    /// When `self` is a `role("textbox")` or `role("searchbox")` wrapper around a single
    /// non-hidden [`text_input`](crate::text_input), the description attaches to that inner editor
    /// rather than the wrapper. Plain unlabelled layout or anchor wrappers around a single
    /// non-hidden control child unwrap to that child. Empty or whitespace-only `text` is ignored.
    ///
    /// ```
    /// # use rune::{TextEdit, TextStyle, row, text_input};
    /// # let edit = TextEdit::default();
    /// let wrapped = row()
    ///     .role("textbox")
    ///     .child(text_input(&edit, TextStyle::new(13.0, 400.0)).label("Token"))
    ///     .append_control_description("Token is required");
    /// # let _ = wrapped;
    /// ```
    pub fn append_control_description(mut self, text: impl AsRef<str>) -> Self {
        let extra = text.as_ref();
        if !extra.trim().is_empty() {
            append_description_in_place(control_target_mut(&mut self), extra);
        }
        self
    }
}

fn unique_input_path(root: &El) -> Option<Vec<usize>> {
    if root.cold.a11y.hidden || root.cold.has_memo() {
        return None;
    }
    if root.cold.input.is_some() {
        return Some(Vec::new());
    }
    let mut stack: Vec<(&El, usize)> = vec![(root, 0)];
    let mut found: Option<Vec<usize>> = None;
    while let Some((node, next_idx)) = stack.last_mut() {
        let node = *node;
        let idx = *next_idx;
        if idx >= node.children.len() {
            stack.pop();
            continue;
        }
        *next_idx = idx + 1;
        let child = &node.children[idx];
        if child.cold.a11y.hidden || child.cold.has_memo() {
            continue;
        }
        if child.cold.input.is_some() {
            if found.is_some() {
                return None;
            }
            found = Some(stack.iter().map(|&(_, next)| next - 1).collect());
            continue;
        }
        if !child.children.is_empty() {
            stack.push((child, 0));
        }
    }
    found
}

fn control_target_mut(el: &mut El) -> &mut El {
    let mut cur = el;
    loop {
        if cur.cold.has_memo() || cur.cold.input.is_some() {
            return cur;
        }
        let role = cur.role_name();
        if matches!(role, "textbox" | "searchbox") {
            if let Some(path) = unique_input_path(cur) {
                for idx in path {
                    cur = &mut cur.children[idx];
                }
            }
            return cur;
        }
        let plain_wrapper = role == "group"
            && !cur.explicit_group()
            && cur.cold.label.as_deref().is_none_or(|l| l.trim().is_empty())
            && !cur.cold.focus.enabled
            && cur.handlers.on_press.is_none()
            && cur
                .cold
                .a11y
                .more
                .as_ref()
                .is_none_or(|m| m.description.is_none() && m.described_by.is_none());
        if plain_wrapper {
            let mut single: Option<usize> = None;
            let mut multiple = false;
            for (idx, child) in cur.children.iter().enumerate() {
                if !child.cold.a11y.hidden {
                    if single.is_some() {
                        multiple = true;
                        break;
                    }
                    single = Some(idx);
                }
            }
            if !multiple
                && let Some(idx) = single
                && !matches!(cur.children[idx].role, RoleTag::TEXT | RoleTag::ICON | RoleTag::IMAGE)
            {
                cur = &mut cur.children[idx];
                continue;
            }
        }
        return cur;
    }
}

fn append_description_in_place(el: &mut El, extra: &str) {
    let more = el.cold_mut().a11y.more();
    let existing = more.description.as_deref().filter(|s| !s.is_empty());
    let joined = match existing {
        Some(d) if d == extra => return,
        Some(d) => {
            let sep = if d.ends_with(['.', '!', '?']) { " " } else { ". " };
            let mut s = String::with_capacity(d.len() + sep.len() + extra.len());
            s.push_str(d);
            s.push_str(sep);
            s.push_str(extra);
            s
        }
        None => extra.to_owned(),
    };
    more.description = Some(Cow::Owned(joined));
}
