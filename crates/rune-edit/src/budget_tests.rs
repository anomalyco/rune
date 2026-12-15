//! Unit tests for [`InputBudget`], [`LengthUnit`], [`BudgetScope`], multi-caret shared budgets,
//! and [`TextEdit::replace_text_recorded`].

use crate::{
    Block, BudgetScope, Caret, Ime, InputBudget, Key, KeyEvent, LengthUnit, Mark, MarkRange, Mods,
    TextEdit,
};

fn key_text(s: &str) -> KeyEvent {
    KeyEvent { key: Key::Text(s.into()), mods: Mods::default() }
}

fn typed(e: &mut TextEdit, s: &str) {
    for c in s.chars() {
        e.key(&key_text(&c.to_string()), None);
    }
}

fn shift_enter() -> KeyEvent {
    KeyEvent { key: Key::Enter, mods: Mods { shift: true, ..Mods::default() } }
}

#[test]
fn input_budget_constructors_and_unit_measurement() {
    let chars = InputBudget::chars(10);
    assert_eq!((chars.max(), chars.unit(), chars.scope()), (10, LengthUnit::Chars, BudgetScope::AllEdits));

    let u16_all = InputBudget::utf16(10);
    assert_eq!((u16_all.max(), u16_all.unit(), u16_all.scope()), (10, LengthUnit::Utf16, BudgetScope::AllEdits));

    let u16_user = InputBudget::utf16_user(16_384);
    assert_eq!(
        (u16_user.max(), u16_user.unit(), u16_user.scope()),
        (16_384, LengthUnit::Utf16, BudgetScope::UserInputOnly)
    );

    let custom = InputBudget::chars(8).with_unit(LengthUnit::Utf16).user_input_only();
    assert_eq!(custom, InputBudget::new(8, LengthUnit::Utf16, BudgetScope::UserInputOnly));
    assert_eq!(custom.with_scope(BudgetScope::AllEdits), InputBudget::utf16(8));

    // ASCII, BMP (2- and 3-byte UTF-8), and non-BMP surrogate pairs (4-byte UTF-8).
    assert_eq!((LengthUnit::Chars.measure("abc"), LengthUnit::Utf16.measure("abc")), (3, 3));
    assert_eq!((LengthUnit::Chars.measure("äİかな"), LengthUnit::Utf16.measure("äİかな")), (4, 4));
    assert_eq!((LengthUnit::Chars.measure("🦀𝄞"), LengthUnit::Utf16.measure("🦀𝄞")), (2, 4));
    assert_eq!((LengthUnit::Chars.char_len('a'), LengthUnit::Utf16.char_len('a')), (1, 1));
    assert_eq!((LengthUnit::Chars.char_len('か'), LengthUnit::Utf16.char_len('か')), (1, 1));
    assert_eq!((LengthUnit::Chars.char_len('🦀'), LengthUnit::Utf16.char_len('🦀')), (1, 2));
    assert_eq!(u16_user.measure("a🦀か"), 4);

    let mut e = TextEdit::new("").with_input_budget(u16_user);
    assert_eq!(e.input_budget(), Some(u16_user));
    assert_eq!(e.max_len(), Some(16_384));
    e.set_input_budget(None);
    assert_eq!(e.input_budget(), None);
    assert_eq!(e.max_len(), None);
}

#[test]
fn utf16_counts_surrogate_pairs_as_two_and_bmp_as_one() {
    // BMP multi-byte characters (2- and 3-byte UTF-8) count as 1 UTF-16 code unit each.
    let mut e = TextEdit::new("ä").with_input_budget(InputBudget::utf16_user(4));
    e.paste("İかなö");
    assert_eq!(e.text, "äİかな");
    assert_eq!(e.text.encode_utf16().count(), 4);

    // Non-BMP emoji counts as 2 UTF-16 units under Utf16, vs 1 scalar under Chars.
    let mut u16 = TextEdit::new("a").with_input_budget(InputBudget::utf16_user(3));
    u16.key(&key_text("🦀"), None);
    assert_eq!(u16.text, "a🦀");
    assert_eq!(u16.text.encode_utf16().count(), 3);
    u16.key(&key_text("b"), None);
    assert_eq!(u16.text, "a🦀", "at 3 UTF-16 units; extra ASCII rejected");

    let mut ch = TextEdit::new("a").with_input_budget(InputBudget::chars(3));
    ch.key(&key_text("🦀"), None);
    ch.key(&key_text("b"), None);
    assert_eq!(ch.text, "a🦀b", "chars budget still counts emoji as 1 scalar");
}

#[test]
fn paste_truncation_never_splits_utf8_surrogates_or_graphemes() {
    // "a🦀b" has UTF-16 lengths: "a" = 1, "🦀" = 2, "b" = 1.
    let mut e = TextEdit::new("").with_input_budget(InputBudget::utf16_user(2));
    e.paste("a🦀b");
    assert_eq!(e.text, "a", "emoji (2 UTF-16 units) cannot split into room=1");

    let mut e = TextEdit::new("").with_input_budget(InputBudget::utf16_user(3));
    e.paste("a🦀b");
    assert_eq!(e.text, "a🦀");

    let mut e = TextEdit::new("").with_input_budget(InputBudget::utf16_user(3));
    e.paste("🦀🦀");
    assert_eq!(e.text, "🦀", "second surrogate pair rejected whole");

    let mut e = TextEdit::new("").with_input_budget(InputBudget::utf16_user(1));
    e.paste("🦀");
    assert_eq!(e.text, "", "single surrogate pair rejected when room is 1");

    // Combining mark sequence (2 UTF-16 units, 1 grapheme) stays whole.
    let mut e = TextEdit::new("x").with_input_budget(InputBudget::utf16_user(2));
    e.paste("e\u{301}z");
    assert_eq!(e.text, "x");
    e.set_input_budget(Some(InputBudget::utf16_user(3)));
    e.paste("e\u{301}z");
    assert_eq!(e.text, "xe\u{301}");

    // Flag emoji (2 regional indicators = 4 UTF-16 units, 1 grapheme) stays whole.
    let mut e = TextEdit::new("").with_input_budget(InputBudget::utf16_user(3));
    e.paste("🇺🇸a");
    assert_eq!(e.text, "");
    e.set_input_budget(Some(InputBudget::utf16_user(4)));
    e.paste("🇺🇸a");
    assert_eq!(e.text, "🇺🇸");

    // ZWJ family emoji (4 emoji * 2 + 3 ZWJ = 11 UTF-16 units, 1 grapheme) stays whole.
    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    assert_eq!(family.encode_utf16().count(), 11);
    let mut e = TextEdit::new("").with_input_budget(InputBudget::utf16_user(10));
    e.paste(family);
    assert_eq!(e.text, "");
    e.set_input_budget(Some(InputBudget::utf16_user(11)));
    e.paste(family);
    assert_eq!(e.text, family);
}

#[test]
fn user_input_only_keeps_programmatic_insert_and_preedit_unrestricted() {
    let mut e = TextEdit::new("ab").with_input_budget(InputBudget::utf16_user(4));
    // Programmatic insert exceeds the budget freely.
    e.insert("🦀🦀");
    assert_eq!(e.text, "ab🦀🦀");
    assert_eq!(e.text.encode_utf16().count(), 6);

    // User typing, paste, IME commit, and insert_user are still capped (text already over cap).
    typed(&mut e, "z");
    e.paste("zz");
    e.insert_user("zz");
    assert_eq!(e.text, "ab🦀🦀");

    // Active IME preedit stays unrestricted while composing; commit is truncated to room.
    let mut c = TextEdit::new("ab").with_input_budget(InputBudget::utf16_user(4));
    c.ime(&Ime::Preedit("🦀🦀🦀".into(), None, Vec::new()));
    assert_eq!(c.preedit().map(|(p, _)| p), Some("🦀🦀🦀"));
    c.ime(&Ime::Commit("🦀🦀".into()));
    assert_eq!(c.text, "ab🦀");
    assert_eq!(c.preedit(), None);

    // finish_composition commits through the same user-input budget.
    let mut f = TextEdit::new("ab").with_input_budget(InputBudget::utf16_user(4));
    f.ime(&Ime::Preedit("🦀x".into(), None, Vec::new()));
    assert!(f.finish_composition());
    assert_eq!(f.text, "ab🦀");

    // Rich paste falls back to truncated plain text under UserInputOnly as well.
    let mut r = TextEdit::new("").rich().with_input_budget(InputBudget::utf16_user(3));
    r.paste_html("<b>a🦀b</b>", "a🦀b");
    assert_eq!((r.text.as_str(), r.marks().len()), ("a🦀", 0));

    // AllEdits (default) still caps programmatic insert.
    let mut all = TextEdit::new("ab").with_input_budget(InputBudget::utf16(4));
    all.insert("🦀🦀");
    assert_eq!(all.text, "ab🦀");
}

#[test]
fn full_rejection_adds_no_undo_step_preserves_selection_and_keeps_typing_run() {
    let mut e = TextEdit::new("a").with_input_budget(InputBudget::utf16_user(3));
    typed(&mut e, "b");
    assert_eq!((e.text.as_str(), e.history_len()), ("ab", (1, 0)));

    // Rejected paste (2 UTF-16 units into 1 unit remaining) must not add an undo step or close
    // the open typing run.
    e.paste("🦀");
    assert_eq!((e.text.as_str(), e.history_len()), ("ab", (1, 0)));
    typed(&mut e, "c");
    assert_eq!((e.text.as_str(), e.history_len()), ("abc", (1, 0)));

    // Backward selection (anchor > focus) stays intact on rejected typing, paste, IME commit,
    // and Shift+Enter.
    e.set_selection(2, 1); // "b" selected backward (1 UTF-16 unit room).
    let before_hist = e.history_len();
    e.key(&key_text("🦀"), None);
    assert_eq!((e.text.as_str(), e.anchor, e.focus, e.history_len()), ("abc", 2, 1, before_hist));
    e.paste("🦀");
    assert_eq!((e.text.as_str(), e.anchor, e.focus, e.history_len()), ("abc", 2, 1, before_hist));
    e.ime(&Ime::Preedit("🦀".into(), None, Vec::new()));
    e.ime(&Ime::Commit("🦀".into()));
    assert_eq!((e.text.as_str(), e.anchor, e.focus, e.history_len()), ("abc", 2, 1, before_hist));

    // Collapsed caret at full cap: Shift+Enter and code-block Tab are also rejected cleanly.
    e.set_caret(3);
    e.key(&shift_enter(), None);
    assert_eq!((e.text.as_str(), e.history_len()), ("abc", before_hist));

    let mut code = TextEdit::new("abc").rich().with_input_budget(InputBudget::utf16_user(3));
    code.set_block(Block::Code);
    let h = code.history_len();
    code.key(&KeyEvent::from(Key::Tab), None);
    assert_eq!((code.text.as_str(), code.history_len()), ("abc", h));
    code.key(&KeyEvent::from(Key::Down), None);
    assert_eq!((code.text.as_str(), code.history_len()), ("abc", h), "leave_trailing_block respects budget");

    // Zero budget rejects all user inserts while permitting deletion.
    let mut zero = TextEdit::new("xy").with_input_budget(InputBudget::utf16_user(0));
    zero.set_selection(0, 1);
    typed(&mut zero, "a");
    assert_eq!((zero.text.as_str(), zero.anchor, zero.focus, zero.history_len()), ("xy", 0, 1, (0, 0)));
    zero.key(&KeyEvent::from(Key::Backspace), None);
    assert_eq!(zero.text, "y");
}

#[test]
fn multi_caret_shares_remaining_budget_for_typing_paste_and_ime() {
    // 2 collapsed carets in "ab" (2 UTF-16 units), budget = 5 (3 remaining).
    // Typing "🦀" (2 UTF-16 units) fits at the first caret only (1 unit left < 2).
    let mut e = TextEdit::new("ab").with_input_budget(InputBudget::utf16_user(5));
    e.set_caret(0);
    assert!(e.add_caret(2));
    e.key(&key_text("🦀"), None);
    assert_eq!(e.text, "🦀ab");
    assert_eq!(e.text.encode_utf16().count(), 4);
    assert_eq!(e.carets(), vec![Caret::caret(4), Caret::caret(6)]);
    assert_eq!(e.history_len(), (1, 0));

    // Undo restores original text and both carets in one step; redo reapplies.
    e.undo();
    assert_eq!(e.text, "ab");
    assert_eq!(e.carets(), vec![Caret::caret(0), Caret::caret(2)]);
    e.redo();
    assert_eq!(e.text, "🦀ab");
    assert_eq!(e.carets(), vec![Caret::caret(4), Caret::caret(6)]);

    // 1 UTF-16 unit remains: typing "x" puts "x" at caret 0 and nothing at caret 1.
    e.key(&key_text("x"), None);
    assert_eq!(e.text, "🦀xab");
    assert_eq!(e.text.encode_utf16().count(), 5);

    // 0 units remain: IME commit at both carets is fully rejected with 0 undo step.
    let hist = e.history_len();
    e.ime(&Ime::Commit("z".into()));
    assert_eq!((e.text.as_str(), e.history_len()), ("🦀xab", hist));

    // Shared budget across multi-caret per-line paste (carets at start and end of "ab").
    let mut p = TextEdit::new("ab").with_input_budget(InputBudget::utf16_user(5));
    p.set_caret(0);
    assert!(p.add_caret(2));
    p.paste("12\n34");
    assert_eq!(p.text, "12ab3");
    assert_eq!(p.carets(), vec![Caret::caret(2), Caret::caret(5)]);
    assert_eq!(p.text.encode_utf16().count(), 5);
}

#[test]
fn multi_caret_selections_pool_budget_and_preserve_unspent_or_rejected_selections() {
    // Full rejection over backward selections adds 0 undo steps and preserves selection direction.
    let mut full = TextEdit::new("abcdef").with_input_budget(InputBudget::utf16_user(4));
    full.set_selection(2, 1); // "b" backward
    assert!(full.add_selection(5, 4)); // "e" backward
    full.key(&key_text("x"), None);
    assert_eq!(full.text, "abcdef");
    assert_eq!((full.anchor, full.focus), (2, 1));
    assert_eq!(full.carets(), vec![Caret::selection(2, 1), Caret::selection(5, 4)]);
    assert_eq!(full.history_len(), (0, 0));

    // Multi-backspace on over-budget text still succeeds.
    full.key(&KeyEvent::from(Key::Backspace), None);
    assert_eq!(full.text, "acdf");

    // Partial rejection where second caret's freed selection is NOT spent keeps it selected.
    let mut partial = TextEdit::new("abcde").with_input_budget(InputBudget::utf16_user(5));
    partial.set_selection(0, 1); // "a"
    assert!(partial.add_selection(2, 3)); // "c"
    partial.paste("x\n🦀"); // caret 0 uses 1 of 2; caret 1 wants 2 > 1 left; "c" (1) fits unspent
    assert_eq!(partial.text, "xbcde");
    assert_eq!(partial.carets(), vec![Caret::caret(1), Caret::selection(2, 3)]);

    // Pooled room where caret 0 spends caret 1's freed room never exceeds cap.
    let mut pooled = TextEdit::new("abcde").with_input_budget(InputBudget::utf16_user(5));
    pooled.set_selection(0, 1); // "a"
    assert!(pooled.add_selection(2, 3)); // "c"
    pooled.paste("123"); // kept="bde" (3), room=2 -> caret 0 gets "12", caret 1 deletes "c"
    assert_eq!(pooled.text, "12bde");
    assert_eq!(pooled.text.encode_utf16().count(), 5);

    // Over-budget text with per-line paste mixing a pure delete ("") and a rejected insert ("xyz"):
    // delete applies, rejected insert keeps its selection untouched.
    let mut mixed = TextEdit::new("abcd").with_input_budget(InputBudget::utf16_user(2));
    mixed.set_selection(0, 1); // "a" -> ""
    assert!(mixed.add_selection(2, 3)); // "c" -> "xyz" (rejected)
    mixed.paste("\nxyz");
    assert_eq!(mixed.text, "bcd");
    assert_eq!(mixed.carets(), vec![Caret::caret(0), Caret::selection(1, 2)]);

    // Multi-caret programmatic insert follows BudgetScope (carets at start and end of "ab").
    let mut prog = TextEdit::new("ab").with_input_budget(InputBudget::utf16_user(3));
    prog.set_caret(0);
    assert!(prog.add_caret(2));
    prog.insert("🦀");
    assert_eq!(prog.text, "🦀ab🦀", "UserInputOnly allows programmatic multi-caret insert");

    let mut capped = TextEdit::new("ab").with_input_budget(InputBudget::utf16(4));
    capped.set_caret(0);
    assert!(capped.add_caret(2));
    capped.insert("🦀");
    assert_eq!(capped.text, "🦀ab", "AllEdits shares budget on programmatic multi-caret insert");
}

#[test]
fn large_16384_utf16_prompt_budget_and_secure_field() {
    let mut prompt = TextEdit::new("").with_input_budget(InputBudget::utf16_user(16_384));
    let prefix = "a".repeat(16_380);
    prompt.paste(&prefix);
    assert_eq!(prompt.text.encode_utf16().count(), 16_380);
    // 4 UTF-16 units remain: "か🦀🦀" needs 1 + 2 + 2 = 5 -> truncates to "か🦀" (3 units).
    prompt.paste("か🦀🦀");
    assert_eq!(prompt.text.encode_utf16().count(), 16_383);
    assert!(prompt.text.ends_with("か🦀"));
    // 1 unit remains: emoji rejected, ASCII fits.
    prompt.key(&key_text("🦀"), None);
    assert_eq!(prompt.text.encode_utf16().count(), 16_383);
    prompt.key(&key_text("!"), None);
    assert_eq!(prompt.text.encode_utf16().count(), 16_384);

    // Secure field respects UTF-16 user budget while keeping programmatic insert unrestricted.
    let mut sec = TextEdit::new("a").secure().with_input_budget(InputBudget::utf16_user(3));
    sec.set_single_line(true);
    sec.paste("🦀z");
    assert_eq!(sec.text, "a🦀");
    sec.set_selection(0, 1);
    sec.paste("🦀");
    assert_eq!((sec.text.as_str(), sec.anchor, sec.focus), ("a🦀", 0, 1));
    sec.insert("LONG");
    assert_eq!(sec.text, "LONG🦀");
}

#[test]
fn replace_text_recorded_creates_discrete_undo_step_and_restores_state() {
    let mut e = TextEdit::new("");
    typed(&mut e, "draft");
    // Plain fields coalesce the whole typing run into one step (only rich fields split `into_empty`).
    assert_eq!(e.history_len(), (1, 0));

    // Recall 1 does NOT coalesce into the open typing run for "draft".
    e.replace_text_recorded("git status");
    assert_eq!((e.text.as_str(), e.anchor, e.focus), ("git status", 10, 10));
    assert_eq!(e.history_len(), (2, 0));

    // Recall 2 adds its own step.
    e.replace_text_recorded("cargo build");
    assert_eq!((e.text.as_str(), e.anchor, e.focus), ("cargo build", 11, 11));
    assert_eq!(e.history_len(), (3, 0));

    // Subsequent typing starts a new step instead of merging into recall 2.
    typed(&mut e, "!");
    assert_eq!(e.text, "cargo build!");
    assert_eq!(e.history_len(), (4, 0));

    // Undo / redo step cleanly through every state.
    e.undo();
    assert_eq!(e.text, "cargo build");
    e.undo();
    assert_eq!(e.text, "git status");
    e.undo();
    assert_eq!(e.text, "draft");
    e.undo();
    assert_eq!(e.text, "");

    e.redo();
    assert_eq!(e.text, "draft");
    e.redo();
    assert_eq!(e.text, "git status");
    e.redo();
    assert_eq!(e.text, "cargo build");
    e.redo();
    assert_eq!(e.text, "cargo build!");
}

#[test]
fn replace_text_recorded_edge_cases_selections_rich_ime_budget_group_secure() {
    // 1. Multi-caret and backward selection restored on undo.
    let mut mc = TextEdit::new("hello world");
    mc.set_selection(4, 1);
    assert!(mc.add_selection(10, 6));
    mc.replace_text_recorded("recalled");
    assert_eq!((mc.text.as_str(), mc.anchor, mc.focus), ("recalled", 8, 8));
    assert!(!mc.has_extra_carets());
    mc.undo();
    assert_eq!(mc.text, "hello world");
    assert_eq!(mc.carets(), vec![Caret::selection(4, 1), Caret::selection(10, 6)]);

    // 2. Identical plain text records 0 steps, keeps redo, cancels IME, moves caret to end.
    let mut same = TextEdit::new("one");
    same.replace_text_recorded("two");
    same.undo();
    assert_eq!((same.text.as_str(), same.history_len()), ("one", (0, 1)));
    same.set_caret(1);
    same.ime(&Ime::Preedit("かな".into(), None, Vec::new()));
    same.replace_text_recorded("one");
    assert_eq!((same.text.as_str(), same.anchor, same.focus), ("one", 3, 3));
    assert_eq!(same.history_len(), (0, 1), "identical plain replacement keeps redo intact");
    assert_eq!(same.preedit(), None, "active IME composition is cancelled");

    // 3. Rich text marks/blocks/soft_breaks cleared on recall and restored on undo (even for same text).
    // Place Mark::Bold on the Paragraph line ("body") because Heading lines strip redundant Bold.
    let body_bold = MarkRange { start: 6, end: 10, mark: Mark::Bold };
    let mut rich = TextEdit::from_parts(
        "title\nbody",
        vec![body_bold.clone()],
        vec![Block::Heading(1), Block::Paragraph],
    )
    .with_soft_breaks(vec![1]);
    assert_eq!(rich.marks(), std::slice::from_ref(&body_bold));
    rich.replace_text_recorded("title\nbody");
    assert!(rich.marks().is_empty());
    assert_eq!(rich.blocks(), &[Block::Paragraph, Block::Paragraph]);
    assert!(rich.soft_breaks().is_empty());
    assert_eq!(rich.history_len(), (1, 0));
    rich.undo();
    assert_eq!(rich.marks(), &[body_bold]);
    assert_eq!(rich.blocks(), &[Block::Heading(1), Block::Paragraph]);
    assert_eq!(rich.soft_breaks(), &[1]);

    // 4. Active IME composition cancelled on non-identical recall; budget does not truncate recall.
    let mut bgt = TextEdit::new("hi").with_input_budget(InputBudget::utf16(3));
    bgt.ime(&Ime::Preedit("かな".into(), None, Vec::new()));
    bgt.replace_text_recorded("longer recalled prompt 🦀");
    assert_eq!(bgt.text, "longer recalled prompt 🦀");
    assert_eq!(bgt.preedit(), None);
    bgt.undo();
    assert_eq!(bgt.text, "hi");

    // 5. Participates in undo_group instead of discarding history.
    let mut grp = TextEdit::new("start");
    grp.insert("!");
    grp.undo_group(|g| {
        g.replace_text_recorded("mid");
        g.insert(" end");
    });
    assert_eq!((grp.text.as_str(), grp.history_len()), ("mid end", (2, 0)));
    grp.undo();
    assert_eq!(grp.text, "start!");
    grp.undo();
    assert_eq!(grp.text, "start");

    // 6. Secure field wipes buffer and records no history.
    let mut sec = TextEdit::new("secret-1").secure();
    sec.replace_text_recorded("secret-2");
    assert_eq!((sec.text.as_str(), sec.history_len()), ("secret-2", (0, 0)));
    sec.undo();
    assert_eq!(sec.text, "secret-2");
}

#[test]
fn pill_insertion_respects_all_edits_budget_atomically() {
    // Exact issue repro: full budget rejects insert_pill and replace_with_pill whole while
    // keeping is_pristine() true.
    let mut e = TextEdit::new("ab").rich().with_input_budget(InputBudget::chars(2));
    assert!(e.is_pristine());
    e.insert_pill("u:ada", "@Ada");
    assert_eq!(e.text, "ab");
    assert_eq!(e.pills().count(), 0);
    assert_eq!((e.anchor, e.focus), (2, 2));
    assert_eq!(e.history_len(), (0, 0));
    assert!(e.is_pristine());

    e.replace_with_pill(1..2, "u:ada", "@Ada");
    assert_eq!(e.text, "ab");
    assert_eq!(e.pills().count(), 0);
    assert_eq!((e.anchor, e.focus), (2, 2));
    assert_eq!(e.history_len(), (0, 0));
    assert!(e.is_pristine());

    // Truncating public `text` directly before a rejected pill must NOT run `sync_invariants()`
    // (which would clamp and merge extra carets or mutate marks/typing state).
    let mut unnorm = TextEdit::new("abcdef").rich().with_input_budget(InputBudget::chars(3));
    unnorm.set_caret(4);
    assert!(unnorm.add_caret(6));
    assert!(unnorm.is_pristine());
    unnorm.text.truncate(2); // "ab"; raw carets (4 and 6) sit past `text.len()`
    unnorm.insert_pill("u:ada", "@Ada");
    assert_eq!(unnorm.text, "ab");
    assert_eq!(unnorm.pills().count(), 0);
    assert!(unnorm.has_extra_carets());
    assert_eq!((unnorm.anchor, unnorm.focus), (4, 4));
    assert_eq!(unnorm.carets(), vec![Caret::caret(2), Caret::caret(2)]);
    assert!(unnorm.is_pristine());

    // Read-only pill expansion clamps stale pill bounds against truncated `text` safely.
    let mut stale_pill = TextEdit::new("").rich();
    stale_pill.insert_pill("p:orig", "@LongPill"); // 0..9
    stale_pill.insert(" xy"); // "@LongPill xy" (bytes 0..12)
    stale_pill.set_input_budget(Some(InputBudget::chars(6)));
    stale_pill.set_caret(10);
    assert!(stale_pill.add_caret(12));
    stale_pill.text.truncate(5); // "@Long" (5 chars); pill mark is still 0..9, carets at 10 & 12
    stale_pill.replace_with_pill(2..3, "p:big", "@TooBig"); // expands to 0..5; 7 > 6 -> rejected
    assert_eq!(stale_pill.text, "@Long");
    assert!(stale_pill.has_extra_carets());
    assert_eq!((stale_pill.anchor, stale_pill.focus), (10, 10));
    stale_pill.replace_with_pill(2..3, "p:ok", "@Fits"); // expands to 0..5; 5 <= 6 -> succeeds
    assert_eq!(stale_pill.text, "@Fits");
    assert_eq!(stale_pill.pills().collect::<Vec<_>>(), vec![(0..5, "p:ok")]);

    // 1 unit remaining: rejected pill does not break an open typing run (subsequent typed coalesces).
    let mut run = TextEdit::new("a").rich().with_input_budget(InputBudget::chars(3));
    typed(&mut run, "b");
    assert_eq!((run.text.as_str(), run.history_len()), ("ab", (1, 0)));
    run.insert_pill("u:ada", "@Ada");
    assert_eq!((run.text.as_str(), run.pills().count(), run.history_len()), ("ab", 0, (1, 0)));
    typed(&mut run, "c");
    assert_eq!((run.text.as_str(), run.history_len()), ("abc", (1, 0)));

    // 1 unit remaining: rejected pill leaves backward primary selection, secondary multi-caret,
    // redo stack, and history_len() completely untouched.
    let mut state = TextEdit::new("abcd").rich().with_input_budget(InputBudget::chars(5));
    state.insert("!");
    state.undo();
    assert_eq!((state.text.as_str(), state.history_len()), ("abcd", (0, 1)));
    state.set_selection(2, 1); // "b" selected backward (room = 2 with "b" replaced, "@Ada" = 4)
    assert!(state.add_caret(4));
    state.insert_pill("u:ada", "@Ada");
    assert_eq!(state.text, "abcd");
    assert_eq!(state.pills().count(), 0);
    assert_eq!((state.anchor, state.focus), (2, 1));
    assert_eq!(state.carets(), vec![Caret::selection(2, 1), Caret::caret(4)]);
    assert_eq!(state.history_len(), (0, 1));

    // Same zero-side-effect guarantee when calling replace_with_pill directly with 1 unit left.
    state.replace_with_pill(4..4, "u:ada", "@Ada");
    assert_eq!(state.text, "abcd");
    assert_eq!(state.pills().count(), 0);
    assert_eq!((state.anchor, state.focus), (2, 1));
    assert_eq!(state.carets(), vec![Caret::selection(2, 1), Caret::caret(4)]);
    assert_eq!(state.history_len(), (0, 1));
    state.redo();
    assert_eq!(state.text, "abcd!");
}

#[test]
fn pill_replacement_exact_fit_and_cover_pills_expansion() {
    // Replacing "@query" in "hi @query" (bytes 3..9) with "@Ada" fits chars(7) exactly.
    let mut mention = TextEdit::new("hi @query").rich().with_input_budget(InputBudget::chars(7));
    mention.replace_with_pill(3..9, "u:ada", "@Ada");
    assert_eq!(mention.text, "hi @Ada");
    assert_eq!((mention.anchor, mention.focus), (7, 7));
    assert_eq!(mention.pills().collect::<Vec<_>>(), vec![(3..7, "u:ada")]);

    // Cutting partially into "@LongPill" (0..9) expands via cover_pills to 0..9 before budgeting.
    let mut expand = TextEdit::new("").rich().with_input_budget(InputBudget::chars(9));
    expand.insert_pill("p:orig", "@LongPill");
    assert_eq!(expand.text, "@LongPill");
    assert_eq!(expand.pills().collect::<Vec<_>>(), vec![(0..9, "p:orig")]);

    // "@MuchLonger" (11 chars > 9) rejects whole, keeping "@LongPill" and its original id intact.
    let hist = expand.history_len();
    expand.replace_with_pill(2..5, "p:too-long", "@MuchLonger");
    assert_eq!(expand.text, "@LongPill");
    assert_eq!(expand.pills().collect::<Vec<_>>(), vec![(0..9, "p:orig")]);
    assert_eq!(expand.history_len(), hist);

    // "@Short" (6 chars <= 9) expands cover_pills to 0..9 and succeeds cleanly.
    expand.replace_with_pill(2..5, "p:short", "@Short");
    assert_eq!(expand.text, "@Short");
    assert_eq!((expand.anchor, expand.focus), (6, 6));
    assert_eq!(expand.pills().collect::<Vec<_>>(), vec![(0..6, "p:short")]);
}

#[test]
fn pill_budget_utf16_vs_chars_and_sanitized_control_chars() {
    // "@🦀" is 2 Unicode scalars (Chars) but 3 UTF-16 code units (Utf16).
    let mut u16_reject = TextEdit::new("a").rich().with_input_budget(InputBudget::utf16(3));
    u16_reject.insert_pill("u:crab", "@🦀");
    assert_eq!(u16_reject.text, "a");
    assert_eq!(u16_reject.pills().count(), 0);

    let mut u16_fit = TextEdit::new("a").rich().with_input_budget(InputBudget::utf16(4));
    u16_fit.insert_pill("u:crab", "@🦀");
    assert_eq!(u16_fit.text, "a@🦀");
    assert_eq!(u16_fit.pills().collect::<Vec<_>>(), vec![(1..6, "u:crab")]);

    let mut chars_fit = TextEdit::new("a").rich().with_input_budget(InputBudget::chars(3));
    chars_fit.insert_pill("u:crab", "@🦀");
    assert_eq!(chars_fit.text, "a@🦀");
    assert_eq!(chars_fit.pills().collect::<Vec<_>>(), vec![(1..6, "u:crab")]);

    // Control characters in label are flattened to spaces before measuring ("@a\r\n" -> "@a  ", 4).
    let mut ctrl_reject = TextEdit::new("").rich().with_input_budget(InputBudget::chars(3));
    ctrl_reject.insert_pill("u:ctrl", "@a\r\n");
    assert_eq!(ctrl_reject.text, "");
    assert_eq!(ctrl_reject.pills().count(), 0);

    let mut ctrl_fit = TextEdit::new("").rich().with_input_budget(InputBudget::chars(4));
    ctrl_fit.insert_pill("u:ctrl", "@a\r\n");
    assert_eq!(ctrl_fit.text, "@a  ");
    assert_eq!(ctrl_fit.pills().collect::<Vec<_>>(), vec![(0..4, "u:ctrl")]);
}

#[test]
fn pill_insertion_stays_unrestricted_under_user_input_only() {
    let mut e = TextEdit::new("ab").rich().with_input_budget(InputBudget::utf16_user(2));
    e.insert_pill("u:ada", "@Ada");
    assert_eq!(e.text, "ab@Ada");
    assert_eq!(e.pills().collect::<Vec<_>>(), vec![(2..6, "u:ada")]);

    e.replace_with_pill(0..2, "u:crab", "@🦀Long");
    assert_eq!(e.text, "@🦀Long@Ada");
    assert_eq!(e.pills().collect::<Vec<_>>(), vec![(0..9, "u:crab"), (9..13, "u:ada")]);
}
