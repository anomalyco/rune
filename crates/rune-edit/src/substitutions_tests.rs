use super::*;

fn key_text(s: &str) -> KeyEvent {
    KeyEvent {
        key: Key::Text(s.into()),
        mods: Mods::default(),
    }
}

fn type_str(edit: &mut TextEdit, s: &str) {
    for ch in s.chars() {
        let mut buf = [0u8; 4];
        let slice = ch.encode_utf8(&mut buf);
        edit.key(&key_text(slice), None);
    }
}

fn cmd_z() -> KeyEvent {
    KeyEvent {
        key: Key::Command('z'),
        mods: Mods { cmd: true, ..Mods::default() },
    }
}

fn cmd_shift_z() -> KeyEvent {
    KeyEvent {
        key: Key::Command('z'),
        mods: Mods { cmd: true, shift: true, ..Mods::default() },
    }
}

#[test]
fn substitutions_are_off_by_default() {
    let mut edit = TextEdit::default();
    assert_eq!(edit.substitutions(), TextSubstitutions::NONE);
    type_str(&mut edit, "\"hello\" don't -- --- omw ");
    assert_eq!(edit.text, "\"hello\" don't -- --- omw ");
}

#[test]
fn smart_quotes_handles_opening_closing_contractions_and_nesting() {
    let mut edit = TextEdit::default()
        .with_substitutions(TextSubstitutions::NONE.with_smart_quotes(true));
    type_str(&mut edit, "He said, \"I don't think 'yes' works\" (\"ok\").");
    assert_eq!(
        edit.text,
        "He said, \u{201C}I don\u{2019}t think \u{2018}yes\u{2019} works\u{201D} (\u{201C}ok\u{201D})."
    );

    let mut nested = TextEdit::default()
        .with_substitutions(TextSubstitutions::NONE.with_smart_quotes(true));
    type_str(&mut nested, "\"'nested'\"");
    assert_eq!(nested.text, "\u{201C}\u{2018}nested\u{2019}\u{201D}");

    // Custom locale quote pair (e.g. German „…“ / ‚…‘).
    let mut de = TextEdit::default()
        .with_substitutions(TextSubstitutions::NONE.with_smart_quotes(true));
    de.set_quote_style(Some(Arc::new(QuoteStyle::from_quad([
        "\u{201E}".into(),
        "\u{201C}".into(),
        "\u{201A}".into(),
        "\u{2018}".into(),
    ]))));
    type_str(&mut de, "\"Hallo\" 'Welt'");
    assert_eq!(de.text, "\u{201E}Hallo\u{201C} \u{201A}Welt\u{2018}");
}

#[test]
fn smart_quotes_cmd_z_reverts_only_the_substitution() {
    let mut edit = TextEdit::new("hello ")
        .with_substitutions(TextSubstitutions::NONE.with_smart_quotes(true));
    edit.set_caret(edit.text.len());
    edit.key(&key_text("\""), None);
    assert_eq!(edit.text, "hello \u{201C}");

    // Single Undo reverts only `“` -> `"`, keeping the typed straight quote.
    edit.key_in_on(&cmd_z(), None, KeyPlatform::Mac);
    assert_eq!(edit.text, "hello \"");
    assert_eq!(edit.focus, "hello \"".len());

    // Redo restores the curly quote.
    edit.key_in_on(&cmd_shift_z(), None, KeyPlatform::Mac);
    assert_eq!(edit.text, "hello \u{201C}");

    // Contraction apostrophe undo keeps straight `'`.
    let mut c = TextEdit::default()
        .with_substitutions(TextSubstitutions::NONE.with_smart_quotes(true));
    type_str(&mut c, "don'");
    assert_eq!(c.text, "don\u{2019}");
    c.key_in_on(&cmd_z(), None, KeyPlatform::Mac);
    assert_eq!(c.text, "don'");
}

#[test]
fn smart_dashes_converts_en_and_em_dash_with_single_step_undo() {
    let mut edit = TextEdit::default()
        .with_substitutions(TextSubstitutions::NONE.with_smart_dashes(true));
    type_str(&mut edit, "a-");
    assert_eq!(edit.text, "a-");

    // `--` -> en-dash `–`
    edit.key(&key_text("-"), None);
    assert_eq!(edit.text, "a\u{2013}");

    // Single Cmd+Z reverts `–` back to `--` without deleting the second `-`.
    edit.key_in_on(&cmd_z(), None, KeyPlatform::Mac);
    assert_eq!(edit.text, "a--");
    assert_eq!(edit.focus, 3);

    // Typing a third `-` after `--` produces em-dash `—`.
    edit.key(&key_text("-"), None);
    assert_eq!(edit.text, "a\u{2014}");
    edit.key_in_on(&cmd_z(), None, KeyPlatform::Mac);
    assert_eq!(edit.text, "a---");

    // Typing three `-` directly: `--` -> `–`, then `-` -> `—`.
    let mut direct = TextEdit::default()
        .with_substitutions(TextSubstitutions::NONE.with_smart_dashes(true));
    type_str(&mut direct, "wait---");
    assert_eq!(direct.text, "wait\u{2014}");

    // A fourth `-` after an em-dash stays a plain `-`.
    direct.key(&key_text("-"), None);
    assert_eq!(direct.text, "wait\u{2014}-");
}

#[test]
fn text_replacement_triggers_on_word_boundaries_and_reverts_cleanly() {
    let mut edit = TextEdit::default()
        .with_substitutions(TextSubstitutions::NONE.with_text_replacement(true))
        .with_text_replacements([
            TextReplacement::new("omw", "On my way!"),
            TextReplacement::new("(c)", "\u{00A9}"),
        ]);

    // Trigger on space; caret stays after the space.
    type_str(&mut edit, "omw ");
    assert_eq!(edit.text, "On my way! ");
    assert_eq!(edit.focus, edit.text.len());

    // Single Cmd+Z reverts the expansion while preserving `omw `.
    edit.key_in_on(&cmd_z(), None, KeyPlatform::Mac);
    assert_eq!(edit.text, "omw ");
    assert_eq!(edit.focus, 4);

    // Must not falsely expand inside a longer word (`fromw `).
    let mut partial = TextEdit::default()
        .with_substitutions(TextSubstitutions::NONE.with_text_replacement(true))
        .with_text_replacements([TextReplacement::new("omw", "On my way!")]);
    type_str(&mut partial, "fromw ");
    assert_eq!(partial.text, "fromw ");

    // Trigger on punctuation (`.`) and punctuation shortcut `(c) `.
    let mut punct = TextEdit::default()
        .with_substitutions(TextSubstitutions::NONE.with_text_replacement(true))
        .with_text_replacements([
            TextReplacement::new("omw", "On my way!"),
            TextReplacement::new("(c)", "\u{00A9}"),
        ]);
    type_str(&mut punct, "(c) omw.");
    assert_eq!(punct.text, "\u{00A9} On my way!.");
    punct.key_in_on(&cmd_z(), None, KeyPlatform::Mac);
    assert_eq!(punct.text, "\u{00A9} omw.");

    // Trigger on Enter inserting a newline in a multi-line field.
    let mut multi = TextEdit::default()
        .with_return_inserts_newline(true)
        .with_substitutions(TextSubstitutions::NONE.with_text_replacement(true))
        .with_text_replacements([TextReplacement::new("omw", "On my way!")]);
    type_str(&mut multi, "omw");
    multi.key(&KeyEvent { key: Key::Enter, mods: Mods::default() }, None);
    assert_eq!(multi.text, "On my way!\n");
    assert_eq!(multi.focus, multi.text.len());
    multi.key_in_on(&cmd_z(), None, KeyPlatform::Mac);
    assert_eq!(multi.text, "omw\n");
    assert_eq!(multi.focus, 4);
}

#[test]
fn substitutions_suppressed_on_secure_code_and_paste() {
    // Secure field never substitutes.
    let mut sec = TextEdit::default()
        .secure()
        .with_substitutions(TextSubstitutions::PROSE)
        .with_text_replacements([TextReplacement::new("omw", "On my way!")]);
    type_str(&mut sec, "\"omw\" -- ");
    assert_eq!(sec.text, "\"omw\" -- ");

    // Rich code block never substitutes.
    let mut code_blk = TextEdit::new("")
        .rich()
        .with_substitutions(TextSubstitutions::PROSE)
        .with_text_replacements([TextReplacement::new("omw", "On my way!")]);
    code_blk.set_block(Block::Code);
    type_str(&mut code_blk, "\"omw\" -- ");
    assert_eq!(code_blk.text, "\"omw\" -- ");

    // Paste never substitutes.
    let mut pasted = TextEdit::default()
        .with_substitutions(TextSubstitutions::PROSE)
        .with_text_replacements([TextReplacement::new("omw", "On my way!")]);
    pasted.paste("\"omw\" -- ");
    assert_eq!(pasted.text, "\"omw\" -- ");

    // Input budget is respected: skip expansion instead of truncating it.
    let mut budgeted = TextEdit::default()
        .with_substitutions(TextSubstitutions::NONE.with_text_replacement(true))
        .with_text_replacements([TextReplacement::new("omw", "On my way!")]);
    budgeted.set_input_budget(Some(InputBudget::chars(5)));
    type_str(&mut budgeted, "omw ");
    assert_eq!(budgeted.text, "omw ");
}

#[test]
fn substitutions_never_overwrite_whole_pills_partial_code_spans_or_concealed_delimiters() {
    // Whole pill matching a text-replacement shortcut stays intact.
    let mut pill = TextEdit::new("")
        .rich()
        .with_substitutions(TextSubstitutions::PROSE)
        .with_text_replacements([TextReplacement::new("omw", "On my way!")]);
    pill.insert_pill("tag:omw", "omw");
    type_str(&mut pill, " ");
    assert_eq!(pill.text, "omw ");
    assert_eq!(pill.pills().collect::<Vec<_>>(), vec![(0..3, "tag:omw")]);

    // Smart dash never replaces a preceding dash pill.
    let mut dash_pill = TextEdit::new("").rich().with_substitutions(TextSubstitutions::PROSE);
    dash_pill.insert_pill("tag:dash", "-");
    type_str(&mut dash_pill, "-");
    assert_eq!(dash_pill.text, "--");
    assert_eq!(dash_pill.pills().collect::<Vec<_>>(), vec![(0..1, "tag:dash")]);

    // Partial inline `Mark::Code` span inside a shortcut blocks expansion even after plain text.
    let mut code = TextEdit::from_parts(
        "omw",
        vec![MarkRange::new(0..2, Mark::Code)],
        vec![Block::Paragraph],
    )
    .with_substitutions(TextSubstitutions::PROSE)
    .with_text_replacements([TextReplacement::new("omw", "On my way!")]);
    code.set_caret(3);
    type_str(&mut code, " ");
    assert_eq!(code.text, "omw ");
    assert_eq!(code.marks(), &[MarkRange::new(0..2, Mark::Code)]);

    // Overlapping concealed delimiters or replacement ranges suppress substitutions.
    let mut concealed = TextEdit::new("--")
        .with_concealed([0..2])
        .with_substitutions(TextSubstitutions::PROSE);
    concealed.set_caret(2);
    type_str(&mut concealed, "-");
    assert_eq!(concealed.text, "---");
    assert_eq!(concealed.concealed(), &[0..2]);

    let mut replaced = TextEdit::new("omw")
        .with_replacements([(0..2, "OM")])
        .with_substitutions(TextSubstitutions::PROSE)
        .with_text_replacements([TextReplacement::new("omw", "On my way!")]);
    replaced.set_caret(3);
    type_str(&mut replaced, " ");
    assert_eq!(replaced.text, "omw ");
    assert_eq!(replaced.replacements(), &[(0..2, "OM".to_owned())]);
}

#[test]
fn smart_period_replaces_double_space_with_single_step_undo_and_guards() {
    assert_eq!(std::mem::size_of::<TextSubstitutions>(), 4);
    assert!(!TextSubstitutions::NONE.smart_period);
    assert!(TextSubstitutions::PROSE.smart_period);
    assert!(TextSubstitutions::NONE.with_smart_period(true).any());

    let subs = TextSubstitutions::NONE.with_smart_period(true);

    // Basic word + Cmd+Z reverts only `". "` -> `"  "`, Cmd+Shift+Z redoes `". "`.
    let mut edit = TextEdit::new("").with_substitutions(subs);
    type_str(&mut edit, "hello ");
    assert!(edit.can_arm_double_space_period(5));
    type_str(&mut edit, " ");
    assert!(edit.try_substitute_double_space_period(6, 7));
    assert_eq!(edit.text, "hello. ");
    assert_eq!((edit.anchor, edit.focus), (7, 7));
    edit.key(&cmd_z(), None);
    assert_eq!(edit.text, "hello  ");
    edit.key(&cmd_shift_z(), None);
    assert_eq!(edit.text, "hello. ");

    // Multi-byte alphanumeric, digits, and closing delimiters qualify.
    for (prefix, expected) in [
        ("caf\u{00E9}", "caf\u{00E9}. "),
        ("in 2026", "in 2026. "),
        ("(ok)", "(ok). "),
        ("[ok]", "[ok]. "),
        ("{ok}", "{ok}. "),
        ("\"ok\"", "\"ok\". "),
        ("'ok'", "'ok'. "),
        ("ok\u{201D}", "ok\u{201D}. "),
        ("ok\u{2019}", "ok\u{2019}. "),
        // Combining marks (NFD accented Latin, stacked marks, Arabic, Devanagari Mn/Mc).
        ("cafe\u{0301}", "cafe\u{0301}. "),
        ("e\u{0301}\u{0327}", "e\u{0301}\u{0327}. "),
        (
            "\u{0643}\u{0650}\u{062A}\u{064E}\u{0627}\u{0628}\u{064C}",
            "\u{0643}\u{0650}\u{062A}\u{064E}\u{0627}\u{0628}\u{064C}. ",
        ),
        (
            "\u{0928}\u{092E}\u{0938}\u{094D}\u{0924}\u{0947}",
            "\u{0928}\u{092E}\u{0938}\u{094D}\u{0924}\u{0947}. ",
        ),
        (
            "\u{0939}\u{093F}\u{0902}\u{0926}\u{0940}",
            "\u{0939}\u{093F}\u{0902}\u{0926}\u{0940}. ",
        ),
        // Emoji clusters (single, VS16, skin tone, ZWJ, flag, keycap).
        ("hi \u{1F600}", "hi \u{1F600}. "),
        ("hi \u{2764}\u{FE0F}", "hi \u{2764}\u{FE0F}. "),
        ("hi \u{1F44D}\u{1F3FD}", "hi \u{1F44D}\u{1F3FD}. "),
        (
            "hi \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
            "hi \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}. ",
        ),
        ("hi \u{1F1FA}\u{1F1F8}", "hi \u{1F1FA}\u{1F1F8}. "),
        ("item 1\u{FE0F}\u{20E3}", "item 1\u{FE0F}\u{20E3}. "),
        ("item #\u{FE0F}\u{20E3}", "item #\u{FE0F}\u{20E3}. "),
        // Non-ASCII closing and final punctuation.
        ("\u{00AB}ok\u{00BB}", "\u{00AB}ok\u{00BB}. "),
        ("\u{300C}ok\u{300D}", "\u{300C}ok\u{300D}. "),
        ("\u{FF08}ok\u{FF09}", "\u{FF08}ok\u{FF09}. "),
    ] {
        let mut e = TextEdit::new(prefix).with_substitutions(subs);
        e.set_caret(prefix.len());
        type_str(&mut e, "  ");
        let n = e.text.len();
        assert!(e.try_substitute_double_space_period(n - 1, n), "expected period after {prefix:?}");
        assert_eq!(e.text, expected);
    }

    // Start-of-text, whitespace, punctuation, opening delimiters, bare marks, and pill sentinel do not.
    for prefix in [
        "",
        " ",
        "hi ",
        "hi.",
        "hi!",
        "hi?",
        "hi,",
        "hi;",
        "hi:",
        "hi-",
        "hi/",
        "(",
        "[",
        "{",
        "hi\u{FFFC}",
        "\u{0301}",
        " \u{0301}",
        "hi.\u{0301}",
        "hi\u{FFFC}\u{0301}",
        "hi\u{203C}",
        "hi\u{200D}",
        "\u{20E3}",
        "\u{1F3FB}",
        "\u{00AB}",
        "\u{300C}",
        "\u{FF08}",
        "hi\u{3002}",
    ] {
        let mut e = TextEdit::new(prefix).with_substitutions(subs);
        e.set_caret(prefix.len());
        type_str(&mut e, " ");
        assert!(!e.can_arm_double_space_period(prefix.len()), "should not arm after {prefix:?}");
        type_str(&mut e, " ");
        let n = e.text.len();
        assert!(!e.try_substitute_double_space_period(n - 1, n), "should not trigger after {prefix:?}");
        assert_eq!(e.text, format!("{prefix}  "));
    }

    // Disabled flag, invalid offsets, secure field, Block::Code, and Mark::Code are skipped.
    let mut off = TextEdit::new("hello  ");
    off.set_caret(7);
    assert!(!off.can_arm_double_space_period(5));
    assert!(!off.try_substitute_double_space_period(6, 7));

    let mut bad = TextEdit::new("hello  ").with_substitutions(subs);
    bad.set_caret(7);
    assert!(!bad.try_substitute_double_space_period(0, 1));
    assert!(!bad.try_substitute_double_space_period(6, 8));
    bad.set_selection(5, 7);
    assert!(!bad.try_substitute_double_space_period(6, 7));

    let mut secure = TextEdit::new("hello").with_substitutions(subs).secure();
    secure.set_caret(5);
    type_str(&mut secure, "  ");
    assert!(!secure.try_substitute_double_space_period(6, 7));
    assert_eq!(secure.text, "hello  ");

    let mut code_blk = TextEdit::new("hello").rich().with_substitutions(subs);
    code_blk.set_block(Block::Code);
    code_blk.set_caret(5);
    type_str(&mut code_blk, " ");
    assert!(!code_blk.can_arm_double_space_period(5));
    type_str(&mut code_blk, " ");
    assert!(!code_blk.try_substitute_double_space_period(6, 7));
    assert_eq!(code_blk.text, "hello  ");

    let mut code_mark = TextEdit::from_parts(
        "foo",
        vec![MarkRange::new(0..3, Mark::Code)],
        vec![Block::Paragraph],
    )
    .with_substitutions(subs);
    code_mark.set_caret(3);
    type_str(&mut code_mark, " ");
    assert!(!code_mark.can_arm_double_space_period(3));
    type_str(&mut code_mark, " ");
    assert!(!code_mark.try_substitute_double_space_period(4, 5));
    assert_eq!(code_mark.text, "foo  ");
}