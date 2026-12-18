//! Integration and conformance tests for `rune-hunspell`.

use rune_hunspell::Dictionary;
use rune_hunspell::FlagMode;
use rune_hunspell::HunspellError;
use rune_hunspell::MAX_SUGGESTIONS;

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn dictionary_is_send_and_sync() {
    assert_send_sync::<Dictionary>();
}

#[test]
fn flag_mode_short_default_and_explicit() {
    let aff = "SET UTF-8\n# leading comment\nSFX S Y 1\nSFX S 0 s .\nSFX # Y 1\nSFX # 0 er .\n";
    let dic = "2\ncat/S\nwork/#\n";
    let dict = Dictionary::new(aff, dic).expect("parse short dict");
    assert_eq!(dict.flag_mode(), FlagMode::Short);
    assert_eq!(dict.len(), 2);
    assert!(!dict.is_empty());
    assert!(dict.check("cat"));
    assert!(dict.check("cats"));
    assert!(dict.check("work"));
    assert!(dict.check("worker"));
    assert!(!dict.check("cater"));

    let explicit = Dictionary::new("FLAG short\nSFX A Y 1\nSFX A 0 s .\n", "1\ndog/A\n")
        .expect("parse explicit short");
    assert_eq!(explicit.flag_mode(), FlagMode::Short);
    assert!(explicit.check("dogs"));
}

#[test]
fn flag_mode_long_valid_and_odd_rejected() {
    let aff = "FLAG long\nPFX UN Y 1\nPFX UN 0 un .\nSFX PL Y 1\nSFX PL 0 s .\n";
    let dic = "1\nkind/UNPL\n";
    let dict = Dictionary::new(aff, dic).expect("parse long dict");
    assert_eq!(dict.flag_mode(), FlagMode::Long);
    assert!(dict.check("kind"));
    assert!(dict.check("unkind"));
    assert!(dict.check("kinds"));
    assert!(dict.check("unkinds"));

    let bad = Dictionary::new("FLAG long\n", "1\nkind/ABC\n");
    assert!(matches!(bad, Err(HunspellError::InvalidFlag { line: 2 })));
}

#[test]
fn flag_mode_num_valid_and_invalid() {
    let aff = "FLAG num\nSFX 100 Y 1\nSFX 100 0 ed .\nSFX 65535 Y 1\nSFX 65535 0 ing .\n";
    let dic = "1\nwalk/100,65535\n";
    let dict = Dictionary::new(aff, dic).expect("parse num dict");
    assert_eq!(dict.flag_mode(), FlagMode::Num);
    assert!(dict.check("walk"));
    assert!(dict.check("walked"));
    assert!(dict.check("walking"));

    assert!(matches!(
        Dictionary::new("FLAG num\n", "1\nwalk/65536\n"),
        Err(HunspellError::InvalidFlag { line: 2 })
    ));
    assert!(matches!(
        Dictionary::new("FLAG num\n", "1\nwalk/1,,2\n"),
        Err(HunspellError::InvalidFlag { line: 2 })
    ));
}

#[test]
fn flag_mode_utf8_non_ascii_flags() {
    let aff = "SET UTF-8\nFLAG UTF-8\nSFX é Y 1\nSFX é 0 s .\nPFX λ Y 1\nPFX λ 0 re .\n";
    let dic = "1\nplay/éλ\n";
    let dict = Dictionary::new(aff, dic).expect("parse utf8 dict");
    assert_eq!(dict.flag_mode(), FlagMode::Utf8);
    assert!(dict.check("play"));
    assert!(dict.check("plays"));
    assert!(dict.check("replay"));
    assert!(dict.check("replays"));
}

#[test]
fn header_validation_bom_crlf_and_unknown_directives() {
    assert_eq!(Dictionary::new("", "").unwrap_err(), HunspellError::MissingWordCount);
    assert_eq!(
        Dictionary::new("", "not-a-count\nhello\n").unwrap_err(),
        HunspellError::InvalidWordCount
    );
    assert!(matches!(
        Dictionary::new("FLAG bogus\n", "0\n"),
        Err(HunspellError::InvalidFlagMode { line: 1 })
    ));

    // UTF-8 BOM, CRLF, approximate word count, unknown directives, and morph fields.
    let aff = "\u{FEFF}SET UTF-8\r\nLANG en_US\r\nWORDCHARS 0123456789'\r\nSFX S Y 1\r\nSFX S 0 s .\r\n";
    let dic = "\u{FEFF}99\r\nhello\tpo:interj\r\ncat/S po:noun\r\nNew York\r\n";
    let dict = Dictionary::new(aff, dic).expect("parse bom crlf");
    assert_eq!(dict.len(), 3);
    assert_eq!(dict.wordchars(), "0123456789'");
    assert!(dict.check("hello"));
    assert!(dict.check("cats"));
    assert!(dict.check("New York"));
    assert!(!dict.check(""));

    let empty = Dictionary::new("", "0\n").expect("empty dict");
    assert!(empty.is_empty());
    assert!(!empty.check("anything"));
}

#[test]
fn affix_conditions_strip_and_fullstrip() {
    let aff = "\
SFX S Y 3
SFX S y ies [^aeiou]y
SFX S 0 s [aeiou]y
SFX S 0 es [sxz]
SFX D Y 1
SFX D 0 -x [a-b]
SFX F Y 1
SFX F ab xy ab
";
    let dic = "6\ncity/S\nboy/S\nbox/S\nfoo-/D\nfoo_/D\nab/F\n";
    let dict = Dictionary::new(aff, dic).expect("parse cond dict");
    assert!(dict.check("cities"));
    assert!(!dict.check("citys"));
    assert!(dict.check("boys"));
    assert!(!dict.check("boies"));
    assert!(dict.check("boxes"));
    // `-` inside `[a-b]` is literal per Hunspell spec.
    assert!(dict.check("foo--x"));
    assert!(!dict.check("foo_-x"));
    // Full-word stripping is disabled unless FULLSTRIP is declared.
    assert!(!dict.check("xy"));

    let full = Dictionary::new(&format!("FULLSTRIP\n{aff}"), dic).expect("parse fullstrip");
    assert!(full.check("xy"));
}

#[test]
fn cross_product_twofold_and_circumfix() {
    let aff = "\
CIRCUMFIX X
NEEDAFFIX !
PFX U Y 1
PFX U 0 un .
PFX R N 1
PFX R 0 re .
SFX S Y 1
SFX S 0 s .
SFX A Y 1
SFX A e ion/S! e
PFX P Y 1
PFX P 0 super/U .
PFX L Y 1
PFX L 0 leg/X .
SFX B Y 1
SFX B 0 bb/LX .
";
    let dic = "5\nkind/US\ndo/RS\ncreate/A\nhero/P\nnagy/B!\n";
    let dict = Dictionary::new(aff, dic).expect("parse affix dict");

    // Cross-product Y vs N.
    assert!(dict.check("unkind"));
    assert!(dict.check("kinds"));
    assert!(dict.check("unkinds"));
    assert!(dict.check("redo"));
    assert!(dict.check("dos"));
    assert!(!dict.check("redos"));

    // 2-fold SFX+SFX where inner suffix carries NEEDAFFIX.
    assert!(dict.check("create"));
    assert!(!dict.check("creation"));
    assert!(dict.check("creations"));

    // 2-fold PFX+PFX continuation.
    assert!(dict.check("superhero"));
    assert!(dict.check("unsuperhero"));

    // Circumfix + stem NEEDAFFIX: only paired prefix + suffix is valid.
    assert!(!dict.check("nagy"));
    assert!(!dict.check("legnagy"));
    assert!(!dict.check("nagybb"));
    assert!(dict.check("legnagybb"));

    // Cross-product NEEDAFFIX/CIRCUMFIX parity with spellbook:
    // - Stem with both flags succeeds when one affix has NEEDAFFIX and the outer affix does not.
    // - Paired circumfixes never bypass NEEDAFFIX on an outer affix (or when both carry it).
    let need_aff = "\
CIRCUMFIX X
NEEDAFFIX !
PFX U Y 1
PFX U 0 un .
SFX A Y 1
SFX A 0 able/! .
PFX L Y 1
PFX L 0 leg/X! .
SFX B Y 1
SFX B 0 bb/LX .
SFX C Y 1
SFX C 0 bb/X! .
SFX D Y 1
SFX D 0 bb/X .
";
    let need_dic = "4\ndo/UA\nnagy/B\nkicsi/LC\njo/LD\n";
    let nd = Dictionary::new(need_aff, need_dic).expect("parse needaffix cross");
    assert!(!nd.check("doable"));
    assert!(nd.check("undoable"));
    assert!(!nd.check("legnagybb")); // outer circumfix L requires an extra affix; stem lacks L
    assert!(!nd.check("legkicsibb")); // both circumfix halves carry NEEDAFFIX
    assert!(nd.check("legjobb")); // stem carries L and D; outer D (no NEEDAFFIX) satisfies L
}

#[test]
fn case_folding_keepcase_and_unicode() {
    let aff = "KEEPCASE K\n";
    let dic = "6\nhello\nParis\nUSA\nstrict/K\nExact/K\n\u{00FC}ber\n";
    let dict = Dictionary::new(aff, dic).expect("parse case dict");

    assert!(dict.check("hello"));
    assert!(dict.check("Hello"));
    assert!(dict.check("HELLO"));
    assert!(!dict.check("hELLO"));

    assert!(!dict.check("paris"));
    assert!(dict.check("Paris"));
    assert!(dict.check("PARIS"));

    assert!(!dict.check("usa"));
    assert!(!dict.check("Usa"));
    assert!(dict.check("USA"));

    // KEEPCASE blocks case-folded matches while keeping exact matches valid.
    assert!(dict.check("strict"));
    assert!(!dict.check("Strict"));
    assert!(!dict.check("STRICT"));
    assert!(dict.check("Exact"));
    assert!(!dict.check("EXACT"));

    // Unicode case folding.
    assert!(dict.check("\u{00FC}ber"));
    assert!(dict.check("\u{00DC}ber"));
    assert!(dict.check("\u{00DC}BER"));
}

#[test]
fn forbiddenword_and_needaffix_and_pseudoroot() {
    let aff = "\
FORBIDDENWORD !
NEEDAFFIX ?
SFX S Y 1
SFX S 0 s .
SFX F Y 1
SFX F 0 bad/! .
";
    let dic = "6\nman/S\nmans/!\nbound/?S\ngood/F\nwell\nwell-well/!\n";
    let dict = Dictionary::new(aff, dic).expect("parse forbidden dict");

    assert!(dict.check("man"));
    assert!(!dict.check("mans"));
    assert!(!dict.check("Mans"));
    assert!(!dict.check("MANS"));
    assert!(!dict.check("bound"));
    assert!(dict.check("bounds"));
    assert!(!dict.check("goodbad"));
    // FORBIDDENWORD on the whole hyphenated form blocks BREAK splitting.
    assert!(!dict.check("well-well"));

    // Legacy PSEUDOROOT alias.
    let alias = Dictionary::new("PSEUDOROOT ?\nSFX S Y 1\nSFX S 0 s .\n", "1\nstem/?S\n")
        .expect("parse pseudoroot");
    assert!(!alias.check("stem"));
    assert!(alias.check("stems"));
}

#[test]
fn compound_rules_positions_min_and_onlyincompound() {
    let aff = "\
COMPOUNDFLAG C
COMPOUNDBEGIN B
COMPOUNDMIDDLE M
COMPOUNDEND E
ONLYINCOMPOUND X
FORBIDDENWORD !
COMPOUNDMIN 3
SFX S Y 1
SFX S 0 s .
";
    let dic = "10\nfoot/CS\nball/C\nwork/XB\nmid/M\nshop/E\nab/C\ncde/C\nfootball/!\nbook/CS\nshelf/C\n";
    let dict = Dictionary::new(aff, dic).expect("parse compound dict");

    assert!(dict.check("ballfoot"));
    assert!(!dict.check("football")); // FORBIDDENWORD overrides compound
    assert!(dict.check("bookshelf"));
    assert!(dict.check("booksshelf"));

    // ONLYINCOMPOUND rejected standalone, allowed inside compound.
    assert!(!dict.check("work"));
    assert!(dict.check("workshop"));
    assert!(dict.check("workmidshop"));
    assert!(dict.check("workmidmidshop"));
    assert!(!dict.check("workmidmidmidshop")); // capped at 4 parts
    assert!(!dict.check("shopwork"));
    assert!(!dict.check("workmid"));

    // COMPOUNDMIN 3 rejects 2-char leading part `ab`.
    assert!(!dict.check("abcde"));

    let min2 = Dictionary::new("COMPOUNDFLAG C\nCOMPOUNDMIN 2\n", "2\nab/C\ncde/C\n")
        .expect("parse min2");
    assert!(min2.check("abcde"));
}

#[test]
fn iconv_and_oconv_roundtrip() {
    let aff = "\
TRY '
ICONV 3
ICONV \u{2019} '
ICONV \u{FB01} fi
ICONV \u{FB01}x FIX
OCONV 1
OCONV ' \u{2019}
";
    let dic = "3\ndon't\nfind\nFIX\n";
    let dict = Dictionary::new(aff, dic).expect("parse conv dict");

    assert!(dict.check("don\u{2019}t"));
    assert!(dict.check("\u{FB01}nd"));
    // Longest-match picks `\u{FB01}x` -> `FIX` before `\u{FB01}` -> `fi`.
    assert!(dict.check("\u{FB01}x"));

    let mut out = Vec::new();
    dict.suggest("dont", &mut out);
    assert!(out.iter().any(|s| s == "don\u{2019}t"), "got {out:?}");

    // Trailing `_` in ICONV/OCONV acts as a word-end anchor (not a literal underscore).
    let anc_aff = "\
TRY abcdefghijklmnopqrstuvwxyz
ICONV 3
ICONV \u{03C3}_ \u{03C2}
ICONV s_ z
ICONV _ ignored
OCONV 1
OCONV z_ \u{03C2}
";
    let anc_dic = "4\ncaz\nsat\nlo\u{03C2}\nzoo\n";
    let ad = Dictionary::new(anc_aff, anc_dic).expect("parse anchored conv");
    assert!(ad.check("cas")); // trailing `s` -> `z`
    assert!(!ad.check("cas_")); // trailing `_` is an anchor, not literal
    assert!(ad.check("sat")); // leading `s` is NOT rewritten to `z`
    assert!(ad.check("lo\u{03C3}")); // Greek trailing sigma -> final sigma
    ad.suggest("ca", &mut out);
    assert!(out.iter().any(|s| s == "ca\u{03C2}"), "got {out:?}");
    ad.suggest("zo", &mut out);
    assert!(out.iter().any(|s| s == "zoo"), "got {out:?}");
    assert!(!out.iter().any(|s| s == "\u{03C2}oo"), "got {out:?}");
}

#[test]
fn suggestions_rep_map_key_try_split_case_and_nosuggest() {
    let aff = "\
TRY esianrtolcdugmphbyfvkwz
KEY qwertyuiop|asdfghjkl|zxcvbnm
NOSUGGEST N
FORBIDDENWORD !
KEEPCASE K
REP 4
REP ph f
REP alot a_lot
REP ^teh$ the
REP tion$ shun
MAP 2
MAP e\u{00E9}
MAP (ss)\u{00DF}
";
    let dic = "\
17
hello
world
the
a
lot
fish
shun
caf\u{00E9}
r\u{00E9}sum\u{00E9}
stra\u{00DF}e
Paris
USA
badword/N
nope/!
strict/K
cat
bat
";
    let dict = Dictionary::new(aff, dic).expect("parse suggest dict");
    let mut out = Vec::new();

    // REP inline and multi-word.
    dict.suggest("phish", &mut out);
    assert_eq!(out.first().map(String::as_str), Some("fish"), "got {out:?}");

    // `out` must be cleared between calls.
    dict.suggest("alot", &mut out);
    assert!(out.iter().any(|s| s == "a lot"), "got {out:?}");
    assert!(!out.iter().any(|s| s == "fish"));

    // MAP single, multi-position, and parenthesized multi-char.
    dict.suggest("cafe", &mut out);
    assert_eq!(out.first().map(String::as_str), Some("caf\u{00E9}"), "got {out:?}");
    dict.suggest("resume", &mut out);
    assert!(out.iter().any(|s| s == "r\u{00E9}sum\u{00E9}"), "got {out:?}");
    dict.suggest("strasse", &mut out);
    assert!(out.iter().any(|s| s == "stra\u{00DF}e"), "got {out:?}");

    // KEY adjacent neighbor substitution (`g` -> `h`).
    dict.suggest("gello", &mut out);
    assert!(out.iter().any(|s| s == "hello"), "got {out:?}");

    // TRY 1-edit: insert, delete, transpose, replace.
    dict.suggest("helo", &mut out);
    assert!(out.iter().any(|s| s == "hello"), "got {out:?}");
    dict.suggest("helllo", &mut out);
    assert!(out.iter().any(|s| s == "hello"), "got {out:?}");
    dict.suggest("teh", &mut out);
    assert!(out.iter().any(|s| s == "the"), "got {out:?}");
    dict.suggest("xat", &mut out);
    assert!(out.iter().any(|s| s == "cat") && out.iter().any(|s| s == "bat"), "got {out:?}");

    // Space split two-word suggestion.
    dict.suggest("helloworld", &mut out);
    assert!(out.iter().any(|s| s == "hello world"), "got {out:?}");

    // Case adaptation & case-only fixes.
    dict.suggest("Helo", &mut out);
    assert!(out.iter().any(|s| s == "Hello"), "got {out:?}");
    dict.suggest("TEH", &mut out);
    assert!(out.iter().any(|s| s == "THE"), "got {out:?}");
    dict.suggest("paris", &mut out);
    assert_eq!(out.first().map(String::as_str), Some("Paris"), "got {out:?}");
    dict.suggest("usa", &mut out);
    assert_eq!(out.first().map(String::as_str), Some("USA"), "got {out:?}");
    dict.suggest("Strict", &mut out);
    assert_eq!(out.first().map(String::as_str), Some("strict"), "got {out:?}");

    // NOSUGGEST is accepted by `check` but omitted from `suggest`.
    assert!(dict.check("badword"));
    dict.suggest("badwrd", &mut out);
    assert!(!out.iter().any(|s| s == "badword"), "got {out:?}");

    // FORBIDDENWORD omitted from `suggest`.
    dict.suggest("nop", &mut out);
    assert!(!out.iter().any(|s| s == "nope"), "got {out:?}");
}

#[test]
fn suggestions_are_deduplicated_and_capped() {
    let aff = "TRY abcdefghijklmnopqrstuvwxyz\n";
    let mut dic = String::from("26\n");
    for b in b'a'..=b'z' {
        dic.push(char::from(b));
        dic.push_str("at\n");
    }
    let dict = Dictionary::new(aff, &dic).expect("parse cap dict");
    let mut out = Vec::new();
    dict.suggest("9at", &mut out);
    assert_eq!(out.len(), MAX_SUGGESTIONS);
    let mut unique = out.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), out.len());
}

#[test]
fn break_default_disabled_and_custom() {
    let dic = "3\nself\ndriving\nfact\n";
    let def = Dictionary::new("", dic).expect("default break");
    assert!(def.check("Self-driving"));
    assert!(def.check("-self-"));
    assert!(!def.check("self--driving"));
    assert!(def.check("self-driving-fact"));

    let disabled = Dictionary::new("BREAK 0\n", dic).expect("break 0");
    assert!(!disabled.check("self-driving"));

    let custom = Dictionary::new("BREAK 1\nBREAK --\n", dic).expect("custom break");
    assert!(custom.check("self--driving"));
    assert!(!custom.check("self-driving"));

    // FORBIDDENWORD pieces are preserved across BREAK recursion and not re-split into valid parts.
    let fdic = "4\nwell\nknown\nfact\nwell-known/!\n";
    let fb = Dictionary::new("FORBIDDENWORD !\n", fdic).expect("forbidden break");
    assert!(!fb.check("well-known"));
    assert!(!fb.check("-well-known"));
    assert!(!fb.check("well-known-"));
    assert!(!fb.check("fact-well-known"));
    assert!(!fb.check("fact-well-known-"));
    assert!(fb.check("fact-known"));
    let multi = Dictionary::new("FORBIDDENWORD !\nBREAK 2\nBREAK /\nBREAK -\n", "4\na\nb\nc\na-b/!\n")
        .expect("multi break");
    assert!(!multi.check("a-b/c"));
}

#[test]
fn add_word_escapes_flags_homonyms_and_validation() {
    let aff = "TRY abcdefghijklmnopqrstuvwxyz\nSFX S Y 1\nSFX S 0 s .\nSFX D Y 1\nSFX D 0 ed .\n";
    let mut dict = Dictionary::new(aff, "2\nlead/S\nlead/D\n").expect("parse homonyms");
    assert!(dict.check("leads"));
    assert!(dict.check("leaded"));

    dict.add("widget/S").expect("add flagged");
    assert!(dict.check("widget"));
    assert!(dict.check("widgets"));
    // Duplicate add is idempotent.
    let len_before = dict.len();
    dict.add("widget/S").expect("add duplicate");
    assert_eq!(dict.len(), len_before);

    // Homonym add merges extra affix flag.
    dict.add("widget/D").expect("add homonym");
    assert!(dict.check("widgeted"));

    // Escaped `/` and `\` match `rune-spell::hunspell::escape_dic_word`.
    dict.add(r"a\/b").expect("add escaped slash");
    dict.add(r"a\\b").expect("add escaped backslash");
    assert!(dict.check("a/b"));
    assert!(dict.check(r"a\b"));
    assert!(!dict.check("a"));

    // Learned word participates in suggestions.
    let mut out = Vec::new();
    dict.suggest("widgt", &mut out);
    assert!(out.iter().any(|s| s == "widget"), "got {out:?}");

    assert_eq!(dict.add("").unwrap_err(), HunspellError::EmptyWord);
    assert_eq!(dict.add("   ").unwrap_err(), HunspellError::EmptyWord);
    assert_eq!(dict.add("a\nb").unwrap_err(), HunspellError::InvalidWord);
}

#[test]
fn malformed_rules_and_bounds_do_not_panic() {
    assert!(matches!(
        Dictionary::new("SFX S Y 1\nSFX S 0 s [abc\n", "0\n"),
        Err(HunspellError::InvalidCondition { .. })
    ));
    assert!(matches!(
        Dictionary::new("SFX S Y 1\nSFX S 0 s []\n", "0\n"),
        Err(HunspellError::InvalidCondition { .. })
    ));
    assert!(matches!(
        Dictionary::new("MAP 1\nMAP (ss\n", "0\n"),
        Err(HunspellError::InvalidMap { .. })
    ));
    // Huge declared REP count must not pre-allocate and OOM when file ends cleanly.
    let huge = Dictionary::new("REP 999999999\n", "1\nhello\n").expect("bounded rep");
    let long = "a".repeat(10_000);
    assert!(!huge.check(&long));
    let mut out = Vec::new();
    huge.suggest(&long, &mut out);
    assert!(out.is_empty());

    // Long input (> 64 chars) skips MAP, and oversized MAP expansions still consume budget cleanly.
    let big_alt = "b".repeat(5_000);
    let map_aff = format!("MAP 1\nMAP a({big_alt})\n");
    let map_dict = Dictionary::new(&map_aff, "1\nhello\n").expect("bounded map");
    let over64 = "a".repeat(200);
    map_dict.suggest(&over64, &mut out);
    assert!(out.is_empty());
    let at64 = "a".repeat(64);
    map_dict.suggest(&at64, &mut out);
    assert!(out.is_empty());
}

#[test]
fn af_flag_aliases_apply_to_dic_affix_continuations_and_add() {
    let aff = "\
AF 2
AF S # plural suffix
AF P
SFX S Y 1
SFX S 0 s .
SFX P Y 1
SFX P 0 er/1 .
";
    let mut dict = Dictionary::new(aff, "2\ncat/1\nwork/2\n").expect("parse AF dict");
    assert!(dict.check("cat"));
    assert!(dict.check("cats"));
    assert!(dict.check("work"));
    assert!(dict.check("worker"));
    assert!(dict.check("workers"));
    assert!(!dict.check("works"));

    // Runtime additions honor both 1-based AF aliases and literal non-numeric flags.
    dict.add("dog/1").expect("add aliased word");
    assert!(dict.check("dogs"));
    dict.add("bird/S").expect("add literal flag word");
    assert!(dict.check("birds"));

    // AF declared before FLAG still decodes using the finalized FLAG mode.
    let before_flag = "AF 1\nAF SS\nFLAG long\nSFX SS Y 1\nSFX SS 0 s .\n";
    let long_dict = Dictionary::new(before_flag, "1\ncat/1\n").expect("AF before FLAG long");
    assert!(long_dict.check("cat"));
    assert!(long_dict.check("cats"));

    // AF 0 leaves the alias table empty (literal flags still apply).
    let empty_af = Dictionary::new("AF 0\nSFX S Y 1\nSFX S 0 s .\n", "1\ncat/S\n")
        .expect("empty AF");
    assert!(empty_af.check("cats"));

    // 0 and out-of-range numeric alias IDs are rejected cleanly in .dic and affix continuations.
    assert!(matches!(
        Dictionary::new("AF 1\nAF S\n", "1\ncat/0\n"),
        Err(HunspellError::InvalidFlag { .. })
    ));
    assert!(matches!(
        Dictionary::new("AF 1\nAF S\n", "1\ncat/2\n"),
        Err(HunspellError::InvalidFlag { .. })
    ));
    assert!(matches!(
        Dictionary::new("AF 1\nAF S\nSFX A Y 1\nSFX A 0 s/0 .\n", "0\n"),
        Err(HunspellError::InvalidFlag { .. })
    ));
    assert!(matches!(
        Dictionary::new("AF 1\nAF S\nSFX A Y 1\nSFX A 0 s/2 .\n", "0\n"),
        Err(HunspellError::InvalidFlag { .. })
    ));
}

#[test]
fn ignore_directive_strips_chars_after_iconv_and_on_stems() {
    let aff = "\
SET UTF-8
IGNORE \u{00AD}\u{064E}\u{064F}
ICONV 1
ICONV ~ \u{00AD}
SFX S Y 1
SFX S 0 s .
";
    let dic = "3\ncat/S\nna\u{00AD}ive\n\u{0643}\u{062A}\u{0628}\n";
    let mut dict = Dictionary::new(aff, dic).expect("parse IGNORE dict");

    assert!(dict.check("cat"));
    assert!(dict.check("c\u{00AD}at"));
    assert!(dict.check("c\u{00AD}a\u{00AD}t\u{00AD}s"));
    assert!(dict.check("c~at"));
    assert!(dict.check("naive"));
    assert!(dict.check("na\u{00AD}ive"));
    assert!(dict.check("\u{0643}\u{064E}\u{062A}\u{064F}\u{0628}"));
    assert!(!dict.check("\u{00AD}\u{00AD}"));
    assert!(!dict.check("d\u{00AD}og"));

    dict.add("b\u{00AD}ird").expect("add word with ignored char");
    assert!(dict.check("bird"));
    assert!(dict.check("bi\u{00AD}rd"));
    assert_eq!(dict.add("\u{00AD}\u{00AD}").unwrap_err(), HunspellError::EmptyWord);
}

#[test]
fn latin1_and_latin9_eight_bit_flags_in_short_and_long_modes() {
    let short_aff = "\
SET ISO8859-15
SFX \u{00E9} Y 1
SFX \u{00E9} 0 s .
SFX \u{00FF} Y 1
SFX \u{00FF} 0 ed .
PFX \u{20AC} Y 1
PFX \u{20AC} 0 re .
SFX \u{0160} Y 1
SFX \u{0160} 0 a .
SFX \u{0161} Y 1
SFX \u{0161} 0 b .
SFX \u{017D} Y 1
SFX \u{017D} 0 c .
SFX \u{017E} Y 1
SFX \u{017E} 0 d .
SFX \u{0152} Y 1
SFX \u{0152} 0 e .
SFX \u{0153} Y 1
SFX \u{0153} 0 f .
SFX \u{0178} Y 1
SFX \u{0178} 0 g .
";
    let short_dic =
        "2\nplay/\u{00E9}\u{00FF}\u{20AC}\nx/\u{0160}\u{0161}\u{017D}\u{017E}\u{0152}\u{0153}\u{0178}\n";
    let short = Dictionary::new(short_aff, short_dic).expect("parse 8-bit short dict");
    assert_eq!(short.flag_mode(), FlagMode::Short);
    assert!(short.check("plays"));
    assert!(short.check("played"));
    assert!(short.check("replay"));
    assert!(short.check("replays"));
    for suffix in ["a", "b", "c", "d", "e", "f", "g"] {
        assert!(short.check(&format!("x{suffix}")), "missing x{suffix}");
    }

    let long_aff = "\
SET ISO8859-15
FLAG long
PFX A\u{00E9} Y 1
PFX A\u{00E9} 0 un .
SFX \u{20AC}\u{0153} Y 1
SFX \u{20AC}\u{0153} 0 s .
";
    let long = Dictionary::new(long_aff, "1\nkind/A\u{00E9}\u{20AC}\u{0153}\n")
        .expect("parse 8-bit long dict");
    assert_eq!(long.flag_mode(), FlagMode::Long);
    assert!(long.check("unkind"));
    assert!(long.check("kinds"));
    assert!(long.check("unkinds"));

    // Bounds count decoded flags rather than UTF-8 bytes.
    let short_cap = "\u{00E9}".repeat(2_048);
    assert!(
        Dictionary::new("SFX \u{00E9} Y 1\nSFX \u{00E9} 0 s .\n", &format!("1\na/{short_cap}\n"))
            .is_ok()
    );
    let short_over = "\u{00E9}".repeat(2_049);
    assert!(matches!(
        Dictionary::new("", &format!("1\na/{short_over}\n")),
        Err(HunspellError::LimitExceeded)
    ));
    let long_cap = "A\u{00E9}".repeat(2_048);
    assert!(
        Dictionary::new(
            "FLAG long\nSFX A\u{00E9} Y 1\nSFX A\u{00E9} 0 s .\n",
            &format!("1\na/{long_cap}\n"),
        )
        .is_ok()
    );
    let long_over = "A\u{00E9}".repeat(2_049);
    assert!(matches!(
        Dictionary::new("FLAG long\n", &format!("1\na/{long_over}\n")),
        Err(HunspellError::LimitExceeded)
    ));

    // Odd scalar counts in Long mode and scalars outside Latin-1/9 are rejected.
    assert!(matches!(
        Dictionary::new("FLAG long\n", "1\nkind/\u{00E9}\n"),
        Err(HunspellError::InvalidFlag { line: 2 })
    ));
    assert!(matches!(
        Dictionary::new("FLAG long\n", "1\nkind/A\u{00E9}B\n"),
        Err(HunspellError::InvalidFlag { line: 2 })
    ));
    assert!(matches!(
        Dictionary::new("SFX \u{03BB} Y 1\nSFX \u{03BB} 0 s .\n", "0\n"),
        Err(HunspellError::InvalidFlag { line: 1 })
    ));
    assert!(matches!(
        Dictionary::new("FLAG long\n", "1\nkind/A\u{03BB}\n"),
        Err(HunspellError::InvalidFlag { line: 2 })
    ));
}

#[test]
fn dic_comments_and_early_terminated_aff_blocks_parse_cleanly() {
    let aff = "\
PFX P Y 5
PFX P 0 un .
PFX P N 1 # reopen P with cross-product disabled
PFX P 0 re .
SFX S Y 1
SFX S 0 s .
SFX R Y 1
SFX R Y 1 .
ICONV 5
ICONV ~ '
ICONV 2
ICONV 0 #
ICONV ^ a
OCONV 5
OCONV ' ~
OCONV 1
OCONV z Z
REP 5
REP ph f
REP 2
REP ck k
REP 1 2
";
    let dic = "\
10
# leading comment
  \t# indented comment
/ leading slash comment
do/PS
No/P
plaY/R
don't
cat
fiz
fish
oak
2b
a#b
";
    let dict = Dictionary::new(aff, dic).expect("parse early-ended aff blocks");
    assert_eq!(dict.len(), 10);
    assert!(dict.check("undo"));
    assert!(dict.check("undos"));
    assert!(dict.check("redo"));
    assert!(!dict.check("redos"));
    assert!(!dict.check("1o"));
    assert!(dict.check("pla1"));
    assert!(dict.check("don~t"));
    assert!(dict.check("c^t"));
    assert!(dict.check("a#b"));
    assert!(dict.check("a0b"));
    assert!(!dict.check("a1b"));

    let mut out = Vec::new();
    dict.suggest("don''t", &mut out);
    assert!(out.iter().any(|s| s == "don~t"), "got {out:?}");
    dict.suggest("fizz", &mut out);
    assert!(out.iter().any(|s| s == "fiZ"), "got {out:?}");
    dict.suggest("phish", &mut out);
    assert!(out.iter().any(|s| s == "fish"), "got {out:?}");
    dict.suggest("oack", &mut out);
    assert!(out.iter().any(|s| s == "oak"), "got {out:?}");
    dict.suggest("1b", &mut out);
    assert!(out.iter().any(|s| s == "2b"), "got {out:?}");

    // Under `FLAG num`, `#` and `/comment` lines are skipped without decoding flags, while
    // escaped `\/` and `\#` remain real stems.
    let num_aff = "FLAG num\nSFX 1 Y 1\nSFX 1 0 s .\n";
    let num_dic = "\
2
# not-a-word/bogus
\t # also ignored
/not-a-flag comment
  /indented slash comment
\\/path/1
\\#tag/1
";
    let mut num = Dictionary::new(num_aff, num_dic).expect("parse FLAG num with comments");
    assert_eq!(num.len(), 2);
    assert!(num.check("/path"));
    assert!(num.check("/paths"));
    assert!(num.check(r"\#tag"));
    assert!(num.check(r"\#tags"));
    assert!(!num.check("#"));
    assert_eq!(num.add("/not-a-flag").unwrap_err(), HunspellError::EmptyWord);
}

#[test]
fn ignore_chars_work_in_suggest_and_affix_strip_rules() {
    let aff = "\
SET UTF-8
IGNORE \u{00AD}
TRY abcdefghijklmnopqrstuvwxyz
ICONV 1
ICONV ~ \u{00AD}
SFX S Y 1
SFX S e\u{00AD} \u{00AD}ies .
SFX T Y 1
SFX T \u{00AD} ed .
PFX P Y 1
PFX P \u{00AD}a un\u{00AD} .
";
    let dic = "4\ncat\ncafe\u{00AD}/S\nwalk\u{00AD}/T\n\u{00AD}able/P\n";
    let dict = Dictionary::new(aff, dic).expect("parse ignore suggest/strip dict");

    assert!(dict.check("cafe"));
    assert!(dict.check("cafies"));
    assert!(dict.check("c\u{00AD}af\u{00AD}ies"));
    assert!(dict.check("walk"));
    assert!(dict.check("walked"));
    assert!(dict.check("able"));
    assert!(dict.check("unble"));

    let mut out = Vec::new();
    dict.suggest("c\u{00AD}x\u{00AD}t", &mut out);
    assert!(out.iter().any(|s| s == "cat"), "got {out:?}");
    dict.suggest("c~x~t", &mut out);
    assert!(out.iter().any(|s| s == "cat"), "got {out:?}");
    dict.suggest("\u{00AD}\u{00AD}", &mut out);
    assert!(out.is_empty(), "got {out:?}");
}

#[test]
fn runtime_add_overrides_base_forbiddenword_and_continuation_keepcase_holds() {
    let aff = "\
FORBIDDENWORD !
KEEPCASE K
TRY abcdefghijklmnopqrstuvwxyz
PFX U Y 1
PFX U 0 un .
PFX V Y 1
PFX V 0 re/K .
SFX S Y 1
SFX S 0 s .
SFX Q Y 1
SFX Q 0 s/K .
SFX A Y 1
SFX A 0 er/Q .
";
    let dic = "6\nbanned/!\nroot/!S\nallowed\nfoo/UQ\nbar/VS\nwork/A\n";
    let mut dict = Dictionary::new(aff, dic).expect("parse override/keepcase dict");

    assert!(!dict.check("banned"));
    assert!(!dict.check("Banned"));
    assert!(!dict.check("root"));
    assert!(!dict.check("roots"));

    dict.add("banned").expect("override bare forbidden");
    assert!(dict.check("banned"));
    assert!(dict.check("Banned"));
    let mut out = Vec::new();
    dict.suggest("banne", &mut out);
    assert!(out.iter().any(|s| s == "banned"), "got {out:?}");

    dict.add("root/S").expect("override affixed forbidden");
    assert!(dict.check("root"));
    assert!(dict.check("roots"));

    assert!(dict.check("allowed"));
    dict.add("allowed/!").expect("add forbidden");
    assert!(!dict.check("allowed"));
    assert!(!dict.check("Allowed"));
    dict.add("fresh/!").expect("add fresh forbidden");
    assert!(!dict.check("fresh"));

    assert!(dict.check("foo"));
    assert!(dict.check("Foo"));
    assert!(dict.check("foos"));
    assert!(!dict.check("Foos"));
    assert!(!dict.check("FOOS"));
    assert!(dict.check("unfoos"));
    assert!(!dict.check("Unfoos"));
    assert!(!dict.check("UNFOOS"));
    assert!(dict.check("rebars"));
    assert!(!dict.check("Rebars"));
    assert!(!dict.check("REBARS"));
    assert!(dict.check("Worker"));
    assert!(dict.check("workers"));
    assert!(!dict.check("Workers"));
    assert!(!dict.check("WORKERS"));
}

#[test]
fn allcaps_matches_mixed_case_and_flagged_allcaps_stems() {
    let aff = concat!(
        "SET UTF-8\nKEEPCASE K\nFORBIDDENWORD !\n",
        "SFX S Y 1\nSFX S 0 s .\nSFX Q Y 1\nSFX Q 0 s/K .\n",
        "SFX P Y 1\nSFX P 0 's .\nSFX O Y 1\nSFX O 0 os .\n",
    );
    let dic = concat!(
        "16\niPhone\nMcDonald\nO'Neil\nMcCaf\u{00E9}\n\u{00E9}Cole\niPad/S\niWatch/Q\n",
        "OD/S\nUNESCO/P\nUnesco\ngHz/K\nbadMix/!\niPod/O\niPodos/!\nmAc/S\nmAc/!\n",
    );
    let mut dict = Dictionary::new(aff, dic).expect("parse allcaps mixed-case dict");
    dict.add("ipodos").expect("add lowercase ipodos");
    dict.add("d'Art").expect("add runtime mixed-case");
    dict.add("iPhone/S").expect("add runtime suffix homonym");
    assert_eq!(dict.len(), 19);

    for good in [
        "iPhone", "IPHONE", "iPhones", "IPHONES", "McDonald", "MCDONALD", "O'Neil", "O'NEIL",
        "McCaf\u{00E9}", "MCCAF\u{00C9}", "\u{00E9}Cole", "\u{00C9}COLE", "iPad", "iPads",
        "IPAD", "IPADS", "IPHONE-IPAD", "iWatch", "IWATCH", "iWatchs", "OD", "ODs", "ODS",
        "UNESCO", "UNESCO's", "UNESCO'S", "Unesco", "gHz", "iPod", "IPOD", "ipodos", "IPODOS",
        "mAcs", "MACS", "d'Art", "D'ART",
    ] {
        assert!(dict.check(good), "expected accepted: {good}");
    }
    for bad in [
        "Iphone", "iphone", "iPhOnE", "Iphones", "Mcdonald", "mcdonald", "O'neil", "o'neil",
        "Mccaf\u{00E9}", "\u{00C9}cole", "Ipad", "Ipads", "Iphone-ipad", "IWATCHS", "Od", "Ods",
        "od", "ods", "Unesco's", "GHZ", "Ghz", "ghz", "badMix", "BADMIX", "ipod", "iPodos", "mAc",
        "MAC", "D'art",
    ] {
        assert!(!dict.check(bad), "expected rejected: {bad}");
    }

    // KEEPCASE blocks ALLCAPS folding on mixed-case stems while preserving the exact entry.
    let kc = Dictionary::new("SET UTF-8\nKEEPCASE K\n", "1\niPhone/K\n").expect("parse kc");
    assert!(kc.check("iPhone"));
    for bad in ["IPHONE", "Iphone", "iphone", "iPhOnE"] {
        assert!(!kc.check(bad), "expected KEEPCASE rejection: {bad}");
    }

    // Runtime add toggles base and added FORBIDDENWORD mixed-case entries in ALLCAPS too.
    dict.add("badMix").expect("override forbidden mixed-case");
    assert!(dict.check("badMix") && dict.check("BADMIX"));
    dict.add("d'Art/!").expect("forbid runtime mixed-case");
    assert!(!dict.check("d'Art") && !dict.check("D'ART"));
    dict.add("O'Neil/!").expect("forbid base mixed-case");
    assert!(!dict.check("O'Neil") && !dict.check("O'NEIL"));

    // Case-only suggestions keep exact mixed-case spelling ahead of ALLCAPS.
    let mut out = Vec::new();
    dict.suggest("iphone", &mut out);
    assert_eq!(out.first().map(String::as_str), Some("iPhone"), "got {out:?}");
    kc.suggest("IPHONE", &mut out);
    assert_eq!(out.first().map(String::as_str), Some("iPhone"), "got {out:?}");
}
