//! First-differing accessibility field descriptions for debug `memo` stale-capture checks.

use crate::el::{A11y, A11yIndex, A11yMore, A11yMoreBox};

use super::{field_dbg, field_opt_dbg};

pub(super) fn diff_a11y(a: &A11y, b: &A11y, is_secure: bool) -> Option<String> {
    let A11y {
        level,
        expanded,
        secure,
        checked,
        disabled,
        hidden,
        unselectable,
        live,
        more,
    } = b;
    cmp_opt_eq!(a.level, level, "level");
    cmp_opt_eq!(a.expanded, expanded, "expanded");
    cmp_eq!(a.secure, secure, "secure");
    cmp_opt_eq!(a.checked, checked, "checked");
    cmp_eq!(a.disabled, disabled, "disabled");
    cmp_eq!(a.hidden, hidden, "hidden");
    cmp_eq!(a.unselectable, unselectable, "unselectable");
    cmp_opt_eq!(a.live, live, "live");
    let diff_slot = |ma: Option<&A11yMoreBox>, mb: Option<&A11yMoreBox>| -> Option<String> {
        let ia = ma.and_then(A11yMoreBox::index).unwrap_or_default();
        let ib = mb.and_then(A11yMoreBox::index).unwrap_or_default();
        if ia != ib
            && let Some(d) = diff_a11y_index(&ia, &ib)
        {
            return Some(d);
        }
        match (
            ma.and_then(A11yMoreBox::full),
            mb.and_then(A11yMoreBox::full),
        ) {
            (None, None) => None,
            (fa, fb) => diff_a11y_more(
                fa.unwrap_or(&A11yMore::EMPTY),
                fb.unwrap_or(&A11yMore::EMPTY),
                is_secure,
            ),
        }
    };
    match (a.more.as_ref(), more.as_ref()) {
        (None, None) => None,
        (Some(ma), Some(mb)) => diff_slot(Some(ma), Some(mb)),
        (None, Some(mb)) => {
            Some(diff_slot(None, Some(mb)).unwrap_or_else(|| "more none -> present".to_owned()))
        }
        (Some(ma), None) => {
            Some(diff_slot(Some(ma), None).unwrap_or_else(|| "more present -> none".to_owned()))
        }
    }
}

fn diff_a11y_index(a: &A11yIndex, b: &A11yIndex) -> Option<String> {
    let A11yIndex {
        set,
        row_count,
        column_count,
        row_index,
        column_index,
        row_span,
        column_span,
    } = b;
    cmp_opt_eq!(a.set, set, "set");
    cmp_opt_eq!(a.row_count, row_count, "row_count");
    cmp_opt_eq!(a.column_count, column_count, "column_count");
    cmp_opt_eq!(a.row_index, row_index, "row_index");
    cmp_opt_eq!(a.column_index, column_index, "column_index");
    cmp_opt_eq!(a.row_span, row_span, "row_span");
    cmp_opt_eq!(a.column_span, column_span, "column_span");
    None
}

fn diff_a11y_more(a: &A11yMore, b: &A11yMore, is_secure: bool) -> Option<String> {
    let A11yMore {
        description,
        role_description,
        value,
        range,
        set: _,
        shortcut,
        active,
        flags,
        sorted,
        href,
        labelled_by,
        described_by,
        row_count: _,
        column_count: _,
        row_index: _,
        column_index: _,
        row_span: _,
        column_span: _,
        has_popup,
        orientation,
        auto_complete,
        current,
        controls,
        owns,
        list_start,
        test_id,
        proxy,
        settle_announce,
    } = b;
    cmp_opt_str!(a.description, description, "description", is_secure);
    cmp_opt_str!(
        a.role_description,
        role_description,
        "role_description",
        is_secure
    );
    cmp_opt_str!(a.value, value, "value", is_secure);
    if a.range != *range {
        return Some(if is_secure {
            "range [redacted] -> [redacted]".to_owned()
        } else {
            field_opt_dbg("range", &a.range, range)
        });
    }
    cmp_opt_str!(a.shortcut, shortcut, "shortcut", is_secure);
    cmp_opt_str!(a.active, active, "active", is_secure);
    if a.flags != *flags {
        cmp_eq!(a.invalid(), &b.invalid(), "invalid");
        cmp_eq!(a.multiselectable(), &b.multiselectable(), "multiselectable");
        cmp_eq!(a.required(), &b.required(), "required");
        cmp_eq!(
            a.disabled_pressable(),
            &b.disabled_pressable(),
            "disabled_pressable"
        );
        cmp_eq!(a.busy(), &b.busy(), "busy");
        cmp_eq!(a.read_only(), &b.read_only(), "read_only");
        cmp_eq!(a.is_hit_box(), &b.is_hit_box(), "hit_box");
        return Some(field_dbg("flags", &a.flags, flags));
    }
    cmp_opt_eq!(a.sorted, sorted, "sorted");
    cmp_opt_str!(a.href, href, "href", is_secure);
    cmp_opt_str!(a.labelled_by, labelled_by, "labelled_by", is_secure);
    cmp_opt_str!(a.described_by, described_by, "described_by", is_secure);
    cmp_opt_eq!(a.has_popup, has_popup, "has_popup");
    cmp_opt_eq!(a.orientation, orientation, "orientation");
    cmp_opt_eq!(a.auto_complete, auto_complete, "auto_complete");
    cmp_opt_eq!(a.current, current, "current");
    cmp_opt_str!(a.controls, controls, "controls", is_secure);
    cmp_opt_str!(a.owns, owns, "owns", is_secure);
    cmp_opt_eq!(a.list_start, list_start, "list_start");
    cmp_opt_str!(a.test_id, test_id, "test_id", is_secure);
    if a.proxy != *proxy {
        cmp_eq!(a.proxy.clip, &proxy.clip, "proxy.clip");
        cmp_opt_eq!(a.proxy.scroll_y, &proxy.scroll_y, "proxy.scroll_y");
        cmp_opt_eq!(a.proxy.selected, &proxy.selected, "proxy.selected");
        cmp_opt_eq!(a.proxy.actions, &proxy.actions, "proxy.actions");
        cmp_eq!(
            a.proxy.text_actions,
            &proxy.text_actions,
            "proxy.text_actions"
        );
        cmp_eq!(a.proxy.omit_bounds, &proxy.omit_bounds, "proxy.omit_bounds");
        cmp_eq!(a.proxy.focused, &proxy.focused, "proxy.focused");
        cmp_eq!(a.proxy.modal, &proxy.modal, "proxy.modal");
        return Some("proxy changed".to_owned());
    }
    if a.settle_announce != *settle_announce {
        return Some(if is_secure {
            "settle_announce [redacted] -> [redacted]".to_owned()
        } else {
            field_opt_dbg("settle_announce", &a.settle_announce, settle_announce)
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::diff_a11y;
    use crate::el::{A11y, el};

    #[test]
    fn diff_a11y_reports_compact_index_and_full_deltas_accurately() {
        let cell_a = el().row_index(1).column_index(2);
        let cell_b = el().row_index(1).column_index(3);
        assert_eq!(
            diff_a11y(&cell_a.cold.a11y, &cell_b.cold.a11y, false).as_deref(),
            Some("column_index 2 -> 3"),
        );

        let set_el = el().position_in_set(2, 5);
        assert_eq!(
            diff_a11y(&A11y::EMPTY, &set_el.cold.a11y, false).as_deref(),
            Some("set none -> (2, 5)"),
        );
        assert_eq!(
            diff_a11y(&set_el.cold.a11y, &A11y::EMPTY, false).as_deref(),
            Some("set (2, 5) -> none"),
        );
        assert_eq!(
            diff_a11y(&A11y::EMPTY, &cell_a.cold.a11y, false).as_deref(),
            Some("row_index none -> 1"),
        );

        let table_a = el().row_count(3).column_count(4);
        let table_b = el().row_count(3).column_count(5);
        assert_eq!(
            diff_a11y(&table_a.cold.a11y, &table_b.cold.a11y, false).as_deref(),
            Some("column_count 4 -> 5"),
        );
        let span_a = el().row_span(2).column_span(2);
        let span_b = el().row_span(3).column_span(2);
        assert_eq!(
            diff_a11y(&span_a.cold.a11y, &span_b.cold.a11y, false).as_deref(),
            Some("row_span 2 -> 3"),
        );

        // Compact vs `Full` with matching index reports only the non-index difference.
        let full_flag = el().position_in_set(2, 5).invalid(true);
        assert_eq!(
            diff_a11y(&set_el.cold.a11y, &full_flag.cold.a11y, false).as_deref(),
            Some("invalid false -> true"),
        );
        assert_eq!(
            diff_a11y(&full_flag.cold.a11y, &set_el.cold.a11y, false).as_deref(),
            Some("invalid true -> false"),
        );
        let full_desc = el().position_in_set(2, 5).description_static("note");
        assert_eq!(
            diff_a11y(&set_el.cold.a11y, &full_desc.cold.a11y, false).as_deref(),
            Some("description none -> \"note\""),
        );
        let full_same = el().position_in_set(2, 5).invalid(true).invalid(false);
        assert_eq!(
            diff_a11y(&set_el.cold.a11y, &full_same.cold.a11y, false),
            None
        );

        // Empty allocated `Full` vs `None` preserves the fallback presence message.
        let empty_full = el().invalid(true).invalid(false);
        assert_eq!(
            diff_a11y(&A11y::EMPTY, &empty_full.cold.a11y, false).as_deref(),
            Some("more none -> present"),
        );
        assert_eq!(
            diff_a11y(&empty_full.cold.a11y, &A11y::EMPTY, false).as_deref(),
            Some("more present -> none"),
        );
    }
}
