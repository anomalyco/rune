//! Conformance and adversarial tests for `COMPOUNDRULE` matching, extended Stage-1 suggestion
//! edits, and bounded n-gram suggestion fallback.

use rune_hunspell::Dictionary;
use rune_hunspell::FlagMode;
use rune_hunspell::HunspellError;
use rune_hunspell::MAX_SUGGESTIONS;

fn suggest(dict: &Dictionary, word: &str) -> Vec<String> {
    let mut out = Vec::new();
    dict.suggest(word, &mut out);
    out
}

#[test]
fn compoundrule_ordinals_onlyincompound_forbidden_and_nosuggest() {
    let aff = "\
SET UTF-8
COMPOUNDMIN 1
ONLYINCOMPOUND c
COMPOUNDRULE 2
COMPOUNDRULE n*1t
COMPOUNDRULE n*mp
";
    let dic = "7\n0/nm\n0th/pt\n1/n1\n1st/p\n1th/tc\n2/nm\n2nd/p\n";
    let dict = Dictionary::new(aff, dic).expect("parse ordinal dict");

    for valid in [
        "1st", "2nd", "10th", "11th", "20th", "21st", "22nd", "100th", "111th", "201st", "1000th",
        "21ST",
    ] {
        assert!(dict.check(valid), "expected valid ordinal: {valid}");
    }
    for invalid in ["1th", "11st", "21th", "2th", "12nd", "22st", "0st", "10st", "211st"] {
        assert!(!dict.check(invalid), "expected invalid ordinal: {invalid}");
    }

    // `n*t` must require at least two parts so standalone `ONLYINCOMPOUND` `1th/tc` stays rejected.
    let star_only = Dictionary::new(
        "COMPOUNDMIN 1\nONLYINCOMPOUND c\nCOMPOUNDRULE 1\nCOMPOUNDRULE n*t\n",
        "2\n1/n\n1th/tc\n",
    )
    .expect("parse n*t dict");
    assert!(!star_only.check("1th"));
    assert!(star_only.check("11th"));
    assert!(star_only.check("111th"));

    // `FORBIDDENWORD` on the whole compound overrides `COMPOUNDRULE`; runtime `add` overrides back.
    let fb_aff = format!("{aff}FORBIDDENWORD !\n");
    let fb_dic = "8\n0/nm\n0th/pt\n1/n1\n1st/p\n1th/tc\n2/nm\n2nd/p\n21st/!\n";
    let mut fb = Dictionary::new(&fb_aff, fb_dic).expect("parse forbidden compound dict");
    assert!(!fb.check("21st"));
    assert!(fb.check("22nd"));
    fb.add("21st").expect("override forbidden compound");
    assert!(fb.check("21st"));

    // `NOSUGGEST` on a compound part still passes `check` but is filtered out of `suggest`.
    let ns_aff = format!("{aff}NOSUGGEST N\nMAXNGRAMSUGS 0\n");
    let ns_dic = "7\n0/nm\n0th/pt\n1/n1\n1st/p\n1th/tc\n2/Nnm\n2nd/p\n";
    let ns = Dictionary::new(&ns_aff, ns_dic).expect("parse nosuggest compound dict");
    assert!(ns.check("21st"));
    assert!(!suggest(&ns, "21stx").iter().any(|s| s == "21st"));
    assert!(suggest(&dict, "21stx").iter().any(|s| s == "21st"));
}

#[test]
fn compoundrule_flag_modes_quantifiers_and_affixes() {
    // Pure-digit `Short` patterns must not be mistaken for a reopened table header count.
    let digit_aff = "COMPOUNDMIN 1\nCOMPOUNDRULE 2\nCOMPOUNDRULE 12\nCOMPOUNDRULE 34\n";
    let digit_dic = "4\nfoo/1\nbar/2\nbaz/3\nqux/4\n";
    let digit = Dictionary::new(digit_aff, digit_dic).expect("parse digit-flag compoundrule");
    assert!(digit.check("foobar"));
    assert!(digit.check("bazqux"));
    assert!(!digit.check("barfoo"));
    assert!(!digit.check("fooqux"));

    // Parenthesized literal metacharacter flags in `Short` mode.
    let meta = Dictionary::new(
        "COMPOUNDMIN 1\nCOMPOUNDRULE 1\nCOMPOUNDRULE (*)(?)\n",
        "2\nfoo/*\nbar/?\n",
    )
    .expect("parse parenthesized metachar flags");
    assert!(meta.check("foobar"));
    assert!(!meta.check("barfoo"));

    // `FlagMode::Long` unparenthesized and parenthesized atoms.
    let long_aff = "\
FLAG long
COMPOUNDMIN 1
COMPOUNDRULE 2
COMPOUNDRULE AA*BB?CC
COMPOUNDRULE (DD)(EE)
";
    let long_dic = "5\na/AA\nb/BB\nc/CC\nd/DD\ne/EE\n";
    let long = Dictionary::new(long_aff, long_dic).expect("parse long compoundrule");
    for ok in ["bc", "ac", "abc", "aabc", "de"] {
        assert!(long.check(ok), "expected valid long compound: {ok}");
    }
    for bad in ["abbc", "ed", "cc", "ab"] {
        assert!(!long.check(bad), "expected invalid long compound: {bad}");
    }

    // `FlagMode::Num` parenthesized atoms.
    let num = Dictionary::new(
        "FLAG num\nCOMPOUNDMIN 1\nCOMPOUNDRULE 1\nCOMPOUNDRULE (100)*(200)?(300)\n",
        "3\nx/100\ny/200\nz/300\n",
    )
    .expect("parse num compoundrule");
    assert!(num.check("xz"));
    assert!(num.check("yz"));
    assert!(num.check("xyz"));
    assert!(num.check("xxz"));
    assert!(!num.check("xyyz"));
    assert!(!num.check("zx"));

    // `FlagMode::Utf8` non-ASCII flags and multi-byte UTF-8 pieces.
    let utf8 = Dictionary::new(
        "SET UTF-8\nFLAG UTF-8\nCOMPOUNDMIN 1\nCOMPOUNDRULE 1\nCOMPOUNDRULE é*λ\n",
        "2\ncafé/é\nbar/λ\n",
    )
    .expect("parse utf8 compoundrule");
    assert!(utf8.check("cafébar"));
    assert!(utf8.check("cafécafébar"));
    assert!(!utf8.check("barcafé"));

    // Trailing optional atoms (`ab?c?`) and single-atom Kleene star (`a*`).
    let opt = Dictionary::new(
        "COMPOUNDMIN 1\nONLYINCOMPOUND z\nCOMPOUNDRULE 1\nCOMPOUNDRULE ab?c?\n",
        "3\nfoo/az\nbar/bz\nbaz/cz\n",
    )
    .expect("parse trailing optional compoundrule");
    assert!(!opt.check("foo"));
    assert!(opt.check("foobar"));
    assert!(opt.check("foobaz"));
    assert!(opt.check("foobarbaz"));
    assert!(!opt.check("foobarbazbaz"));

    let star = Dictionary::new(
        "COMPOUNDMIN 1\nONLYINCOMPOUND z\nCOMPOUNDRULE 1\nCOMPOUNDRULE a*\n",
        "1\nfoo/az\n",
    )
    .expect("parse a* compoundrule");
    assert!(!star.check("foo"));
    assert!(star.check("foofoo"));
    assert!(star.check("foofoofoo"));

    // Affix continuation flag supplying a `COMPOUNDRULE` flag.
    let cont = Dictionary::new(
        "COMPOUNDMIN 1\nSFX S Y 1\nSFX S 0 s/a .\nCOMPOUNDRULE 1\nCOMPOUNDRULE ab\n",
        "2\ncat/S\ndog/b\n",
    )
    .expect("parse continuation compoundrule");
    assert!(cont.check("catsdog"));
    assert!(!cont.check("catdog"));

    // `KEEPCASE` blocks case-folded `COMPOUNDRULE` matches.
    let kc = Dictionary::new(
        "COMPOUNDMIN 1\nKEEPCASE K\nCOMPOUNDRULE 1\nCOMPOUNDRULE ab\n",
        "2\nfoo/aK\nbar/b\n",
    )
    .expect("parse keepcase compoundrule");
    assert!(kc.check("foobar"));
    assert!(!kc.check("Foobar"));
    assert!(!kc.check("FOOBAR"));

    // Default `COMPOUNDMIN` (3) rejects 2-char parts.
    let min3 = Dictionary::new(
        "COMPOUNDRULE 1\nCOMPOUNDRULE ab\n",
        "3\nab/a\nabc/a\ncde/b\n",
    )
    .expect("parse default compoundmin");
    assert!(!min3.check("abcde"));
    assert!(min3.check("abccde"));

    // Empty `COMPOUNDRULE 0` table parses cleanly.
    let empty = Dictionary::new("COMPOUNDRULE 0\n", "1\nhello\n").expect("parse empty rules");
    assert!(empty.check("hello"));
}

#[test]
fn compoundrule_allows_closing_paren_flag_without_grouping() {
    let aff = "SET UTF-8\nCOMPOUNDMIN 1\nCOMPOUNDRULE 2\nCOMPOUNDRULE )k\nCOMPOUNDRULE a)*\n";
    let dic = "3\nfoo/)\nbar/k\nbaz/a\n";
    let dict = Dictionary::new(aff, dic).expect("parse COMPOUNDRULE with ')' flag");
    assert!(dict.check("foobar"));
    assert!(dict.check("foo"));
    assert!(dict.check("bazfoo"));
    assert!(dict.check("bazfoofoo"));
    assert!(!dict.check("barfoo"));

    let long_aff = "FLAG long\nCOMPOUNDMIN 1\nCOMPOUNDRULE 1\nCOMPOUNDRULE a)bb\n";
    let long_dic = "2\nfoo/a)\nbar/bb\n";
    let long_dict = Dictionary::new(long_aff, long_dic).expect("parse long ')' flag");
    assert!(long_dict.check("foobar"));
    assert!(!long_dict.check("barfoo"));
}

#[test]
fn compoundrule_malformed_patterns_and_bounds() {
    for pat in ["(a", "(a))", ")(a)", "*a", "?a", "a**", "a*?", "a??"] {
        let aff = format!("COMPOUNDRULE 1\nCOMPOUNDRULE {pat}\n");
        assert!(
            matches!(Dictionary::new(&aff, "0\n"), Err(HunspellError::InvalidDirective { line: 2 })),
            "expected InvalidDirective for pattern {pat:?}"
        );
    }
    assert!(matches!(
        Dictionary::new("COMPOUNDRULE 1\nCOMPOUNDRULE ()\n", "0\n"),
        Err(HunspellError::InvalidFlag { line: 2 })
    ));
    assert!(matches!(
        Dictionary::new("COMPOUNDRULE 1\nCOMPOUNDRULE\n", "0\n"),
        Err(HunspellError::InvalidDirective { line: 2 })
    ));
    assert!(matches!(
        Dictionary::new("FLAG long\nCOMPOUNDRULE 1\nCOMPOUNDRULE ABC\n", "0\n"),
        Err(HunspellError::InvalidFlag { line: 3 })
    ));
    assert!(matches!(
        Dictionary::new("FLAG long\nCOMPOUNDRULE 1\nCOMPOUNDRULE a*\n", "0\n"),
        Err(HunspellError::InvalidDirective { line: 3 })
    ));
    assert!(matches!(
        Dictionary::new("FLAG num\nCOMPOUNDRULE 1\nCOMPOUNDRULE 100\n", "0\n"),
        Err(HunspellError::InvalidFlag { line: 3 })
    ));
    assert!(matches!(
        Dictionary::new("FLAG num\nCOMPOUNDRULE 1\nCOMPOUNDRULE (100,200)\n", "0\n"),
        Err(HunspellError::InvalidFlag { line: 3 })
    ));

    // Per-rule atom limit (256 allowed, 257 rejected).
    let ok_256 = format!("COMPOUNDRULE 1\nCOMPOUNDRULE {}\n", "a".repeat(256));
    assert!(Dictionary::new(&ok_256, "0\n").is_ok());
    let bad_257 = format!("COMPOUNDRULE 1\nCOMPOUNDRULE {}\n", "a".repeat(257));
    assert_eq!(Dictionary::new(&bad_257, "0\n").unwrap_err(), HunspellError::LimitExceeded);

    // Total rule limit (4,096 allowed, 4,097 rejected).
    let mut rules_ok = String::from("COMPOUNDRULE 4096\n");
    for _ in 0..4_096 {
        rules_ok.push_str("COMPOUNDRULE a\n");
    }
    assert!(Dictionary::new(&rules_ok, "0\n").is_ok());
    let mut rules_bad = String::from("COMPOUNDRULE 4097\n");
    for _ in 0..4_097 {
        rules_bad.push_str("COMPOUNDRULE a\n");
    }
    assert_eq!(Dictionary::new(&rules_bad, "0\n").unwrap_err(), HunspellError::LimitExceeded);

    // Total atom limit (257 * 256 = 65,792 > 65,536 rejected).
    let mut atoms_bad = String::from("COMPOUNDRULE 257\n");
    let row = "a".repeat(256);
    for _ in 0..257 {
        atoms_bad.push_str("COMPOUNDRULE ");
        atoms_bad.push_str(&row);
        atoms_bad.push('\n');
    }
    assert_eq!(Dictionary::new(&atoms_bad, "0\n").unwrap_err(), HunspellError::LimitExceeded);

    // Length bound and adversarial NFA backtracking finish cleanly without hanging.
    let adv_aff = format!("COMPOUNDMIN 1\nCOMPOUNDRULE 1\nCOMPOUNDRULE {}\n", "a*".repeat(64));
    let adv = Dictionary::new(&adv_aff, "1\na/a\n").expect("parse adversarial compoundrule");
    assert!(adv.check(&"a".repeat(60)));
    assert!(!adv.check(&"a".repeat(65)));
    assert!(!adv.check(&format!("{}b", "a".repeat(63))));
}

#[test]
fn stage1_extended_edits_and_nosplitsugs() {
    let dic = "10\ncaper\nworld\nspark\noparsl\nrestaurant\nabcude\nremember\nbanana\nabcdef\nabécd\n";
    let dict = Dictionary::new("SET UTF-8\nMAXNGRAMSUGS 0\n", dic).expect("parse stage1 dict");

    // Long transpose (`2 <= j - i <= 4`) and rejection at distance 5.
    assert!(suggest(&dict, "pacer").iter().any(|s| s == "caper"));
    assert!(suggest(&dict, "lorwd").iter().any(|s| s == "world"));
    assert!(suggest(&dict, "kpars").iter().any(|s| s == "spark"));
    assert!(suggest(&dict, "lparso").is_empty());

    // Character move left/right by `2..=4` scalars (including multi-byte UTF-8).
    assert!(suggest(&dict, "restaraunt").iter().any(|s| s == "restaurant"));
    assert!(suggest(&dict, "uabcde").iter().any(|s| s == "abcude"));
    assert!(suggest(&dict, "éabcd").iter().any(|s| s == "abécd"));

    // Doubled 2- and 3-char sequence collapse.
    assert!(suggest(&dict, "rememember").iter().any(|s| s == "remember"));
    assert!(suggest(&dict, "bananana").iter().any(|s| s == "banana"));
    assert!(suggest(&dict, "abcabcdef").iter().any(|s| s == "abcdef"));

    // `NOSPLITSUGS` suppresses two-word space splits.
    let split_dic = "2\nhello\nworld\n";
    let with_split = Dictionary::new("MAXNGRAMSUGS 0\n", split_dic).expect("split dict");
    let no_split = Dictionary::new("MAXNGRAMSUGS 0\nNOSPLITSUGS\n", split_dic).expect("nosplit");
    assert!(suggest(&with_split, "helloworld").iter().any(|s| s == "hello world"));
    assert!(!suggest(&no_split, "helloworld").iter().any(|s| s == "hello world"));

    // A two-word split must not suppress the n-gram fallback when no single word matched.
    let both = Dictionary::new("SET UTF-8\n", "3\ntom\nmorow\ntomorrow\n").expect("split+ngram");
    let out = suggest(&both, "tommorow");
    assert!(out.iter().any(|s| s == "tom morow"), "expected split in {out:?}");
    assert!(out.iter().any(|s| s == "tomorrow"), "expected n-gram fallback in {out:?}");
}

#[test]
fn ngram_suggest_issue_8885_and_case_adaptation() {
    let aff = "SET UTF-8\nTRY esianrtolcdugmphbyfvkwzESIANRTOLCDUGMPHBYFVKWZ'\n";
    let dic = "7\ntomorrow\ndisappoint\nrestaurant\nrhythm\nbridge\nWednesday\nbizarre\n";
    let dict = Dictionary::new(aff, dic).expect("parse issue 8885 dict");

    assert_eq!(suggest(&dict, "tommorow").first().map(String::as_str), Some("tomorrow"));
    assert_eq!(suggest(&dict, "dissapoint").first().map(String::as_str), Some("disappoint"));
    assert!(suggest(&dict, "restaraunt").iter().any(|s| s == "restaurant"));
    assert_eq!(suggest(&dict, "rythym").first().map(String::as_str), Some("rhythm"));
    assert!(suggest(&dict, "brigde").iter().any(|s| s == "bridge"));
    assert!(suggest(&dict, "wednsday").iter().any(|s| s == "Wednesday"));

    // Case adaptation for `InitCap` and `AllCap`.
    assert_eq!(suggest(&dict, "Tommorow").first().map(String::as_str), Some("Tomorrow"));
    assert_eq!(suggest(&dict, "TOMMOROW").first().map(String::as_str), Some("TOMORROW"));

    // Unrelated repeated-character garbage yields no suggestions even with `bizarre` present.
    assert!(suggest(&dict, "zzzzzz").is_empty());

    // `KEEPCASE` blocks uppercased adaptation and falls back to exact stored casing.
    let kc = Dictionary::new("KEEPCASE K\n", "1\ntomorrow/K\n").expect("keepcase ngram");
    assert_eq!(suggest(&kc, "TOMMOROW").first().map(String::as_str), Some("tomorrow"));
}

#[test]
fn ngram_suggest_directives_affixes_filters_and_bounds() {
    let dic = "2\ntomorrow\ntomorrows\n";

    // `MAXNGRAMSUGS 0` disables fallback; `MAXNGRAMSUGS 1` caps emissions.
    let off = Dictionary::new("MAXNGRAMSUGS 0\n", dic).expect("maxngramsugs 0");
    assert!(suggest(&off, "tommorow").is_empty());
    let one = Dictionary::new("MAXNGRAMSUGS 1\n", dic).expect("maxngramsugs 1");
    assert_eq!(suggest(&one, "tommorow"), vec!["tomorrow"]);

    // `MAXDIFF` and `ONLYMAXDIFF` filtering (plus clamping values > 10 and rejecting non-digits).
    let strict = Dictionary::new("MAXDIFF 0\nONLYMAXDIFF\n", dic).expect("strict maxdiff");
    assert!(suggest(&strict, "tommorow").is_empty());
    let fallback = Dictionary::new("MAXDIFF 0\n", dic).expect("fallback maxdiff");
    assert_eq!(suggest(&fallback, "tommorow"), vec!["tomorrow"]);
    assert!(Dictionary::new("MAXDIFF 99\n", dic).is_ok());
    assert!(matches!(
        Dictionary::new("MAXDIFF abc\n", dic),
        Err(HunspellError::InvalidNumber { line: 1 })
    ));
    assert!(matches!(
        Dictionary::new("MAXDIFF -1\n", dic),
        Err(HunspellError::InvalidNumber { line: 1 })
    ));
    assert!(matches!(
        Dictionary::new("MAXNGRAMSUGS abc\n", dic),
        Err(HunspellError::InvalidNumber { line: 1 })
    ));

    // `FORBIDDENWORD`, `NOSUGGEST`, `ONLYINCOMPOUND`, and runtime `add` overrides.
    let filter_aff = "FORBIDDENWORD !\nNOSUGGEST N\nONLYINCOMPOUND c\n";
    let filter_dic = "3\ntomorrow/!\ndisappoint/N\nrhythm/c\n";
    let mut filtered = Dictionary::new(filter_aff, filter_dic).expect("filtered dict");
    assert!(suggest(&filtered, "tommorow").is_empty());
    assert!(suggest(&filtered, "dissapoint").is_empty());
    assert!(suggest(&filtered, "rythym").is_empty());
    filtered.add("tomorrow").expect("override forbidden tomorrow");
    assert_eq!(suggest(&filtered, "tommorow"), vec!["tomorrow"]);
    filtered.add("tomorrow/!").expect("re-forbid tomorrow");
    assert!(suggest(&filtered, "tommorow").is_empty());

    let mut base_fb = Dictionary::new("FORBIDDENWORD !\n", "1\ntomorrow\n").expect("base dict");
    base_fb.add("tomorrow/!").expect("forbid base word");
    assert!(suggest(&base_fb, "tommorow").is_empty());

    // 1-fold `SFX`, `NEEDAFFIX` + cross-product `PFX+SFX`, and paired `CIRCUMFIX`.
    let affix_aff = "\
SET UTF-8
CIRCUMFIX X
NEEDAFFIX !
PFX U Y 1
PFX U 0 un .
PFX L Y 1
PFX L 0 leg/X .
SFX D Y 1
SFX D 0 ed .
SFX A Y 1
SFX A 0 able/! .
SFX B Y 1
SFX B 0 bb/LX .
";
    let affix_dic = "3\ndisappoint/D\ndo/UA\nnagy/B!\n";
    let affix = Dictionary::new(affix_aff, affix_dic).expect("affix ngram dict");
    assert!(suggest(&affix, "dissapointed").iter().any(|s| s == "disappointed"));
    let undo = suggest(&affix, "unndoabll");
    assert!(undo.iter().any(|s| s == "undoable"), "expected undoable in {undo:?}");
    assert!(!undo.iter().any(|s| s == "doable" || s == "do"));
    let circ = suggest(&affix, "lengnagyb");
    assert!(circ.iter().any(|s| s == "legnagybb"), "expected legnagybb in {circ:?}");
    assert!(!circ.iter().any(|s| s == "nagy" || s == "legnagy" || s == "nagybb"));

    // `OCONV` is applied to emitted n-gram suggestions.
    let oconv = Dictionary::new("SET UTF-8\nOCONV 1\nOCONV o ø\n", "1\ntomorrow\n")
        .expect("oconv dict");
    assert_eq!(suggest(&oconv, "tommorow"), vec!["tømørrøw"]);

    // Inputs longer than 64 scalars (and multi-scalar lowercase expansions) exit cleanly.
    assert!(suggest(&affix, &"a".repeat(65)).is_empty());
    assert!(suggest(&affix, &"\u{0130}".repeat(64)).is_empty());

    // Bounded expansion under many candidate stems and suffixes.
    let mut big_aff = String::from("SFX S Y 50\n");
    for i in 0..50 {
        big_aff.push_str(&format!("SFX S 0 s{i} .\n"));
    }
    let mut big_dic = String::from("100\n");
    for i in 0..100 {
        big_dic.push_str(&format!("alpha{i}/S\n"));
    }
    let big = Dictionary::new(&big_aff, &big_dic).expect("big ngram dict");
    assert!(suggest(&big, "alhpa99xx").len() <= MAX_SUGGESTIONS);
}

#[test]
fn twofold_pfx_sfx_validates_outer_conditions_and_fullstrip_per_derivation_order() {
    let cond_aff = "\
NEEDAFFIX !
PFX P Y 1
PFX P 0 un .
SFX S Y 1
SFX S 0 s na
PFX Q Y 1
PFX Q x u/T .
PFX R Y 1
PFX R y w/! .
SFX T Y 1
SFX T 0 s xa
SFX U Y 1
SFX U 0 s ya
PFX O Y 1
PFX O z m .
SFX Z Y 1
SFX Z 0 s za
PFX V Y 1
PFX V 0 v ay
PFX K Y 1
PFX K 0 k/W ay
SFX W Y 1
SFX W x y .
";
    let cond_dic = "6\na/PS\nxa/Q\nya/RU\nza/OZ\nax/VW\nax/K\n";
    let cond = Dictionary::new(cond_aff, cond_dic).expect("parse 2-fold condition dict");

    // Outer `SFX` condition satisfied only after inner `PFX` supplies `n` (`a -> una -> unas`).
    assert!(cond.check("unas"));
    assert!(!cond.check("as"));
    // Inner `PFX` invalidates outer `SFX` condition when `s_outer` is forced (no `p_outer` path).
    assert!(!cond.check("uas"));
    assert!(!cond.check("was"));
    // `p_outer` still validates `SFX` on the stem first (`za -> zas -> mas`).
    assert!(cond.check("mas"));
    // Outer `PFX` condition satisfied only after inner `SFX` (`ax -> ay -> vay`), not `s_outer`.
    assert!(cond.check("vay"));
    assert!(!cond.check("kay"));

    let fs_aff = "\
PFX A Y 1
PFX A 0 re .
SFX B Y 1
SFX B a y ea
SFX C Y 1
SFX C c z/A .
PFX D Y 1
PFX D a zo .
SFX E Y 1
SFX E b 0 .
PFX F Y 1
PFX F d p/G .
PFX H Y 1
PFX H e r .
SFX G Y 1
SFX G 0 q .
PFX M Y 1
PFX M b mb/N .
SFX N Y 1
SFX N zz b .
";
    let fs_dic = "6\na/AB\nc/C\nab/DE\nd/F\ne/HG\nzz/M\n";
    let no_full = Dictionary::new(fs_aff, fs_dic).expect("parse no-fullstrip dict");
    let with_full =
        Dictionary::new(&format!("FULLSTRIP\n{fs_aff}"), fs_dic).expect("parse fullstrip dict");

    // `s_outer` avoids full-stripping `a` and checks `sfx.cond` (`ea`) on `re + a = rea`.
    assert!(no_full.check("rey"));
    assert!(!no_full.check("y"));
    // `p_outer`-only `c -> z -> rez` full-strips `c` and requires `FULLSTRIP`.
    assert!(!no_full.check("rez"));
    assert!(with_full.check("rez"));
    // `ab -> zob -> zo` stays valid via `s_outer` even though stripping `D` leaves an empty tail.
    assert!(no_full.check("zo"));
    assert!(with_full.check("zo"));
    // `s_outer`-only `d -> p -> pq` full-strips `d` and requires `FULLSTRIP`; `p_outer` passes.
    assert!(!no_full.check("pq"));
    assert!(with_full.check("pq"));
    assert!(no_full.check("rq"));
    // Overlapping `pfx_add` (`mb`) and `sfx_add` (`b`) must not fabricate `s_outer` on `zz`.
    assert!(!no_full.check("mb"));
    assert!(!with_full.check("mb"));

    // Valid overlapping `s_outer` (`a -> rea -> rey` and `xz -> abz -> ac`) without `FULLSTRIP`.
    let overlap_aff = "\
PFX A Y 1
PFX A 0 re .
SFX B Y 1
SFX B ea ey ea
PFX C Y 1
PFX C x ab .
SFX D Y 1
SFX D bz c .
";
    let overlap = Dictionary::new(overlap_aff, "2\na/AB\nxz/CD\n").expect("parse overlap dict");
    assert!(overlap.check("rey"));
    assert!(!overlap.check("ey"));
    assert!(overlap.check("ac"));
}

#[test]
fn ignore_chars_in_affix_conditions_match_before_and_after_ignore_directive() {
    let rules = "\
SFX S Y 1
SFX S 0 s e\u{00AD}
SFX T Y 1
SFX T 0 s \u{00AD}\u{064E}
SFX C Y 1
SFX C 0 s [a\u{00AD}]
SFX E Y 1
SFX E 0 s [\u{00AD}\u{064E}]
SFX N Y 1
SFX N 0 s [^\u{00AD}]
SFX Q Y 1
SFX Q 0 s a[^\u{00AD}]
SFX M Y 1
SFX M 0 s [^\u{00AD}a]
PFX P Y 1
PFX P 0 un \u{064E}k\u{00AD}
";
    let dic = "14\ncafe\u{00AD}/S\ncar/S\ncat/T\nbeta/C\nbetb/C\ndog/E\nbird/N\npa/Q\npax/Q\na/Q\nla/M\nlb/M\nkind/P\nbind/P\n";

    for aff in [
        format!("SET UTF-8\nIGNORE \u{00AD}\u{064E}\n{rules}"),
        format!("SET UTF-8\n{rules}IGNORE \u{00AD}\u{064E}\n"),
    ] {
        let dict = Dictionary::new(&aff, dic).expect("parse IGNORE condition dict");
        assert!(dict.check("cafes"));
        assert!(dict.check("caf\u{00AD}e\u{064E}s"));
        assert!(!dict.check("cars"));
        assert!(dict.check("cats"));
        assert!(dict.check("ca\u{064E}ts"));
        assert!(dict.check("betas"));
        assert!(!dict.check("betbs"));
        assert!(!dict.check("dogs"));
        assert!(!dict.check("dog\u{00AD}s"));
        assert!(dict.check("birds"));
        assert!(!dict.check("pas"));
        assert!(dict.check("paxs"));
        assert!(!dict.check("as"));
        assert!(!dict.check("las"));
        assert!(dict.check("lbs"));
        assert!(dict.check("unkind"));
        assert!(dict.check("un\u{00AD}k\u{064E}ind"));
        assert!(!dict.check("unbind"));
    }
}

#[test]
fn allcaps_matches_mixed_case_and_flagged_allcaps_stems() {
    let aff = concat!(
        "SET UTF-8\nKEEPCASE K\nFORBIDDENWORD !\n",
        "SFX S Y 1\nSFX S 0 s .\nSFX Q Y 1\nSFX Q 0 s/K .\n",
        "SFX P Y 1\nSFX P 0 's .\nSFX O Y 1\nSFX O 0 os .\nPFX U Y 1\nPFX U 0 un .\n",
    );
    let dic = concat!(
        "19\niPhone\nMcDonald\nO'Neil\nMcCaf\u{00E9}\n\u{00E9}Cole\niPad/S\niWatch/Q\n",
        "OD/S\nUNESCO/P\nUnesco\ngHz/K\nbadMix/!\niPod/O\niPodos/!\nmAc/!\nmaC\n",
        "iPhone-iPad/!\neBay/S\neBays/!\n",
    );
    let mut dict = Dictionary::new(aff, dic).expect("parse allcaps mixed-case dict");
    dict.add("ipodos").expect("add lowercase ipodos");
    dict.add("d'Art").expect("add runtime mixed-case");
    dict.add("iPhone/SU").expect("add runtime suffix/prefix homonym");
    assert_eq!(dict.len(), 22);

    for good in [
        "iPhone", "IPHONE", "iPhones", "IPHONES", "uniPhone", "UNIPHONE", "McDonald", "MCDONALD",
        "O'Neil", "O'NEIL", "McCaf\u{00E9}", "MCCAF\u{00C9}", "\u{00E9}Cole", "\u{00C9}COLE",
        "iPad", "iPads", "IPAD", "IPADS", "IPHONE-MCDONALD", "iWatch", "IWATCH", "iWatchs", "OD",
        "ODs", "ODS", "UNESCO", "UNESCO's", "UNESCO'S", "Unesco", "gHz", "iPod", "IPOD", "ipodos",
        "IPODOS", "maC", "MAC", "d'Art", "D'ART", "eBay", "EBAY",
    ] {
        assert!(dict.check(good), "expected accepted: {good}");
    }
    for bad in [
        "Iphone", "iphone", "iPhOnE", "Iphones", "Uniphone", "uniphone", "Mcdonald", "mcdonald",
        "O'neil", "o'neil", "Mccaf\u{00E9}", "\u{00C9}cole", "Ipad", "Ipads", "Iphone-ipad",
        "IPHONE-IPAD", "IWATCHS", "Od", "Ods", "od", "ods", "Unesco's", "GHZ", "Ghz", "ghz",
        "badMix", "BADMIX", "ipod", "iPodos", "mAc", "D'art", "eBays", "EBAYS",
    ] {
        assert!(!dict.check(bad), "expected rejected: {bad}");
    }

    // Forbidden affixed mixed-case entry stays rejected without an independent lowercase match.
    let fb = Dictionary::new("SET UTF-8\nFORBIDDENWORD !\nSFX S Y 1\nSFX S 0 s .\n", "2\niPhone/S\niPhones/!\n")
        .expect("parse forbidden affixed dict");
    assert!(fb.check("iPhone") && fb.check("IPHONE"));
    assert!(!fb.check("iPhones") && !fb.check("IPHONES"));

    // Forbidden bare homonym does not block an independently linked affixed form.
    let hom = Dictionary::new("SET UTF-8\nFORBIDDENWORD !\nSFX S Y 1\nSFX S 0 s .\n", "2\nmAc/S\nmAc/!\n")
        .expect("parse homonym dict");
    assert!(!hom.check("mAc") && !hom.check("MAC"));
    assert!(hom.check("mAcs") && hom.check("MACS"));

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
    assert_eq!(suggest(&dict, "iphone").first().map(String::as_str), Some("iPhone"));
    assert_eq!(suggest(&kc, "IPHONE").first().map(String::as_str), Some("iPhone"));
}

#[test]
fn allcaps_compounds_unicode_folding_and_multiword_suggest_guards() {
    let cpd_aff = "SET UTF-8\nCOMPOUNDFLAG C\nCOMPOUNDMIN 2\nKEEPCASE K\n";
    let cpd = Dictionary::new(cpd_aff, "6\nSun/C\niPhone/C\niPad/C\napp/C\nOD/C\ngHz/KC\n")
        .expect("parse compound allcaps");
    for good in ["SuniPhone", "SUNIPHONE", "IPHONEIPAD", "IPHONEAPP", "IPHONEOD", "ODIPHONE"] {
        assert!(cpd.check(good), "expected accepted compound: {good}");
    }
    for bad in ["Suniphone", "suniphone", "Iphoneipad", "Iphoneapp", "SUNGHZ"] {
        assert!(!cpd.check(bad), "expected rejected compound: {bad}");
    }

    let lc_cpd = Dictionary::new(cpd_aff, "2\nsun/C\niPhone/C\n").expect("parse lower compound");
    assert!(lc_cpd.check("SUNIPHONE") && !lc_cpd.check("suniphone") && !lc_cpd.check("Suniphone"));

    let rule_cpd = Dictionary::new(
        "SET UTF-8\nCOMPOUNDMIN 2\nCOMPOUNDRULE 1\nCOMPOUNDRULE ab\n",
        "2\nSun/a\niPhone/b\n",
    )
    .expect("parse compoundrule allcaps");
    assert!(rule_cpd.check("SUNIPHONE") && !rule_cpd.check("Suniphone"));

    // Unicode expanding/folding scalars: ß/ẞ -> SS, İ -> I\u{0307}, σ/ς -> Σ.
    let uni_aff = "SET UTF-8\nCOMPOUNDFLAG C\nSFX S Y 1\nSFX S 0 s .\n";
    let uni = Dictionary::new(
        uni_aff,
        "4\nSun/C\nStra\u{00DF}enBahn/CS\na\u{0130}/S\ni\u{039F}\u{03C2}\n",
    )
    .expect("parse unicode allcaps");
    for good in [
        "Stra\u{00DF}enBahn",
        "STRASSENBAHN",
        "STRA\u{1E9E}ENBAHN",
        "STRASSENBAHNS",
        "SUNSTRASSENBAHN",
        "a\u{0130}",
        "A\u{0130}",
        "A\u{0130}S",
        "i\u{039F}\u{03C2}",
        "I\u{039F}\u{03A3}",
    ] {
        assert!(uni.check(good), "expected accepted unicode: {good}");
    }
    for bad in [
        "Stra\u{00DF}enbahn",
        "Strassenbahn",
        "strassenbahn",
        "Sunstrassenbahn",
        "AI",
        "Ai\u{0307}",
        "I\u{03BF}\u{03C2}",
    ] {
        assert!(!uni.check(bad), "expected rejected unicode: {bad}");
    }
    assert_eq!(suggest(&uni, "strassenbahn").first().map(String::as_str), Some("Stra\u{00DF}enBahn"));

    // Forbidden and NOSUGGEST multiword stems must not leak via per-word fallback.
    let mw = Dictionary::new(
        "SET UTF-8\nTRY NY\nFORBIDDENWORD !\nNOSUGGEST N\n",
        "9\nNew\nYork\nNew York/!\nSan\nJose\nSan Jose/N\nLos\nAngeles\nLos Angeles\n",
    )
    .expect("parse multiword dict");
    assert!(!mw.check("NEW YORK"));
    assert!(mw.check("SAN JOSE"));
    for q in ["new york", "New york"] {
        let out = suggest(&mw, q);
        assert!(!out.iter().any(|s| s == "New York" || s == "NEW YORK"), "q={q} got {out:?}");
    }
    let sj = suggest(&mw, "san jose");
    assert!(!sj.iter().any(|s| s == "San Jose" || s == "SAN JOSE"), "got {sj:?}");
    assert_eq!(suggest(&mw, "los angeles").first().map(String::as_str), Some("Los Angeles"));
}

#[test]
fn allcaps_probe_is_independent_of_unrelated_entries() {
    let aff = "SET UTF-8\nSFX S Y 1\nSFX S 0 s .\n";
    let mut base = Dictionary::new(aff, "1\nSTRASSE\n").expect("parse STRASSE");
    let with_mixed = Dictionary::new(aff, "2\nSTRASSE\niPhone\n").expect("parse STRASSE+iPhone");
    let with_flagged = Dictionary::new(aff, "2\nSTRASSE\nOD/S\n").expect("parse STRASSE+OD/S");
    let flagged_only = Dictionary::new(aff, "1\nSTRASSE/S\n").expect("parse STRASSE/S");

    for d in [&base, &with_mixed, &with_flagged, &flagged_only] {
        assert!(d.check("STRASSE"));
        assert!(!d.check("STRA\u{1E9E}E"), "unflagged/standalone STRASSE must not match STRAẞE");
    }
    base.add("iPhone").expect("add unrelated mixed-case");
    assert!(!base.check("STRA\u{1E9E}E"));
    base.add("OD/S").expect("add unrelated flagged all-caps");
    assert!(!base.check("STRA\u{1E9E}E"));
    assert!(base.check("ODS") && !base.check("Ods"));

    // Unflagged fold-expanding all-caps stems stay inactive regardless of unrelated entries.
    let mut sharp = Dictionary::new(aff, "1\nI\u{1E9E}\n").expect("parse Iẞ");
    assert!(sharp.check("I\u{1E9E}") && !sharp.check("ISS"));
    sharp.add("iPhone").expect("add unrelated mixed-case");
    assert!(!sharp.check("ISS"));

    // Standalone flagged all-caps stem works without any mixed-case entries in the dictionary.
    let od = Dictionary::new(aff, "1\nOD/S\n").expect("parse OD/S");
    assert!(od.check("OD") && od.check("ODs") && od.check("ODS"));
    assert!(!od.check("Od") && !od.check("Ods") && !od.check("od") && !od.check("ods"));
}

#[test]
fn flag_mode_utf8_emoji_variation_selector_flags() {
    // Mirrors LibreOffice / RLA-ES `es_ES.aff`, which uses `☎️` (`U+260E U+FE0F`) under
    // `FLAG UTF-8`, alongside mixed VS15/bare spellings, adjacent flags, and Plane-1 emojis.
    let aff = "\
SET UTF-8
FLAG UTF-8
FORBIDDENWORD \u{26A0}\u{FE0F}
NEEDAFFIX \u{2693}\u{FE0F}
PFX \u{260E}\u{FE0F} Y 3
PFX \u{260E}\u{FE0F} 0 tel e
PFX \u{260E} 0 teler r
PFX \u{260E}\u{FE0E} 0 tele [^er]
SFX A Y 1
SFX A 0 s .
SFX \u{1F170}\u{FE0F} Y 1
SFX \u{1F170}\u{FE0F} 0 o .
SFX \u{1F4DE} Y 1
SFX \u{1F4DE} 0 a .
SFX \u{2708}\u{FE0F} Y 1
SFX \u{2708}\u{FE0F} 0 ed/\u{260E}\u{FE0F} .
SFX B\u{E0100} Y 1
SFX B\u{E0100} 0 es .
";
    let dic = "\
10
emisor/\u{260E}\u{FE0F}
radio/\u{260E}\u{FE0F}
fono/\u{260E}\u{FE0F}
foo/\u{260E}\u{FE0F}A
bar/\u{260E}A
baz/A\u{260E}\u{FE0F}
malo/\u{26A0}\u{FE0F}
raiz/\u{2693}\u{FE0F}\u{1F170}\u{FE0F}\u{1F4DE}
walk/\u{2708}\u{FE0F}
box/B\u{E0100}
";
    let mut dict = Dictionary::new(aff, dic).expect("parse utf8 emoji variation-selector dict");
    assert_eq!(dict.flag_mode(), FlagMode::Utf8);

    // Exact `es_ES.aff`-style `PFX ☎️ Y 3` rules (single-flag field stores base scalar `U+260E`).
    assert!(dict.check("emisor") && dict.check("telemisor"));
    assert!(!dict.check("teleemisor") && !dict.check("teleremisor"));
    assert!(dict.check("radio") && dict.check("telerradio"));
    assert!(!dict.check("teleradio") && !dict.check("telradio"));
    assert!(dict.check("fono") && dict.check("telefono"));
    assert!(!dict.check("telfono") && !dict.check("telerfono") && !dict.check("fonos"));

    // Adjacent flags (`☎️A`, bare `☎A`, `A☎️`) expand both flags, and distinct emoji flags
    // (`☎️` -> `U+260E` vs `✈️` -> `U+2708`) do not collide even though `.dic` preserves `U+FE0F`.
    assert!(dict.check("foo") && dict.check("foos") && dict.check("telefoo"));
    assert!(dict.check("telefoos") && !dict.check("telfoo") && !dict.check("fooed"));
    assert!(dict.check("telebar") && dict.check("bars") && dict.check("telebars"));
    assert!(dict.check("telebaz") && dict.check("bazs") && dict.check("telebazs"));

    // Single-flag special directives, Plane-1 emojis (with and without VS16), VS17 supplement,
    // continuation flags, and runtime `Dictionary::add` (preserving literal `U+FE0F`).
    assert!(!dict.check("malo"));
    assert!(!dict.check("raiz") && dict.check("raizo") && dict.check("raiza"));
    assert!(!dict.check("raized"));
    assert!(dict.check("walk") && dict.check("walked") && dict.check("telewalked"));
    assert!(!dict.check("telewalk"));
    assert!(dict.check("boxes"));
    dict.add("eco/\u{260E}\u{FE0F}").expect("add stem with emoji flag");
    dict.add("red/\u{260E}\u{FE0F}\u{FE0F}").expect("add stem with repeated VS16");
    dict.add("sel/\u{FE0F}").expect("add stem carrying bare VS16 flag");
    assert!(dict.check("teleco") && dict.check("telerred"));
    assert!(dict.check("sel") && !dict.check("telesel"));

    // Flag lists (`.dic` and `AF` aliases) and `COMPOUNDRULE` preserve every UTF-8 scalar
    // (matching Hunspell v1.7.6 `hashmgr.cxx` / `affixmgr.cxx`): `COMPOUNDRULE ☎️A` expands to
    // `[U+260E, U+FE0F, 'A']` and rejects `foo/☎` + `bar/A` unless the `U+FE0F` atom matches.
    let af_and_cr = "\
FLAG UTF-8
COMPOUNDMIN 1
ONLYINCOMPOUND \u{2693}\u{FE0F}
AF 1
AF \u{260E}\u{FE0F}A
PFX \u{260E}\u{FE0F} Y 1
PFX \u{260E}\u{FE0F} 0 tel .
SFX A Y 1
SFX A 0 s .
COMPOUNDRULE 1
COMPOUNDRULE \u{260E}\u{FE0F}A
";
    let af_dic = "5\nfoo/\u{260E}\nbar/A\nmid/\u{FE0F}\nboth/\u{260E}\u{FE0F}\u{2693}\u{FE0F}\nali/1\n";
    let cr = Dictionary::new(af_and_cr, af_dic).expect("parse AF and COMPOUNDRULE with VS16");
    assert!(cr.check("telali") && cr.check("alis") && cr.check("telalis"));
    assert!(cr.check("telfoo") && !cr.check("both"));
    assert!(!cr.check("foobar") && !cr.check("bothbar") && !cr.check("alibar"));
    assert!(cr.check("foomidbar") && cr.check("foobothbar") && cr.check("fooalibar"));
    assert!(!cr.check("barfoo") && !cr.check("midbar"));

    let paren_cr = Dictionary::new(
        "FLAG UTF-8\nCOMPOUNDMIN 1\nCOMPOUNDRULE 1\nCOMPOUNDRULE (\u{260E})(\u{FE0F})(A)\n",
        "3\nfoo/\u{260E}\nmid/\u{FE0F}\nbar/A\n",
    )
    .expect("parse parenthesized literal VS16 compoundrule");
    assert!(!paren_cr.check("foobar") && paren_cr.check("foomidbar"));

    // Per-entry flag decoding counts every preserved scalar (up to `MAX_FLAGS_PER_SET * 2 = 2048`
    // before deduplication).
    let vs_cap = "\u{260E}\u{FE0F}".repeat(1_024);
    assert!(
        Dictionary::new(
            "FLAG UTF-8\nPFX \u{260E}\u{FE0F} Y 1\nPFX \u{260E}\u{FE0F} 0 tel .\n",
            &format!("1\nfoo/{vs_cap}\n"),
        )
        .is_ok()
    );
    let vs_over = "\u{260E}\u{FE0F}".repeat(1_025);
    assert_eq!(
        Dictionary::new("FLAG UTF-8\n", &format!("1\nfoo/{vs_over}\n")).unwrap_err(),
        HunspellError::LimitExceeded
    );
}

#[test]
fn flag_mode_utf8_rejects_invalid_multichar_and_leading_variation_selector() {
    for (aff, expected_line) in [
        ("FLAG UTF-8\nPFX AB Y 1\nPFX AB 0 un .\n", 2),
        ("FLAG UTF-8\nPFX \u{260E}\u{FE0F}A Y 1\n", 2),
        ("FLAG UTF-8\nPFX \u{260E}\u{2708} Y 1\n", 2),
        ("FLAG UTF-8\nPFX \u{FE0F} Y 1\n", 2),
        ("FLAG UTF-8\nPFX \u{FE0F}A Y 1\n", 2),
        ("FLAG UTF-8\nPFX \u{260E}\u{FE0F} Y 1\nPFX AB 0 un .\n", 3),
        ("FLAG UTF-8\nPFX \u{260E}\u{FE0F} Y 1\nPFX \u{FE0F} 0 un .\n", 3),
        ("FLAG UTF-8\nNEEDAFFIX \u{FE0F}\n", 2),
        ("FLAG UTF-8\nONLYINCOMPOUND AB\n", 2),
        ("FLAG UTF-8\nNOSUGGEST \u{FE0F}\n", 2),
        ("FLAG UTF-8\nFORBIDDENWORD \u{FE0F}A\n", 2),
        ("FLAG UTF-8\nCOMPOUNDRULE 1\nCOMPOUNDRULE (\u{260E}\u{FE0F})\n", 3),
        ("FLAG UTF-8\nCOMPOUNDRULE 1\nCOMPOUNDRULE (\u{FE0F}A)\n", 3),
        ("FLAG UTF-8\nCOMPOUNDRULE 1\nCOMPOUNDRULE (\u{260E}\u{FE0F}A)\n", 3),
        ("FLAG short\nPFX A\u{FE0F} Y 1\n", 2),
        ("FLAG long\nPFX A\u{FE0F} Y 1\n", 2),
        ("FLAG num\nPFX 1\u{FE0F} Y 1\n", 2),
    ] {
        assert_eq!(
            Dictionary::new(aff, "0\n").unwrap_err(),
            HunspellError::InvalidFlag { line: expected_line },
            "expected InvalidFlag at line {expected_line} for {aff:?}"
        );
    }

    // Flag lists (`.dic`) and unparenthesized `COMPOUNDRULE` preserve bare `U+FE0F` scalars.
    for dic in ["1\nfoo/\u{FE0F}\n", "1\nfoo/\u{FE0F}A\n"] {
        assert!(Dictionary::new("FLAG UTF-8\n", dic).is_ok(), "expected Ok for {dic:?}");
    }
    for pat in ["\u{FE0F}A", "(A)\u{FE0F}", "\u{260E}*\u{FE0F}"] {
        let aff = format!("FLAG UTF-8\nCOMPOUNDRULE 1\nCOMPOUNDRULE {pat}\n");
        assert!(Dictionary::new(&aff, "0\n").is_ok(), "expected Ok for pattern {pat:?}");
    }
}
