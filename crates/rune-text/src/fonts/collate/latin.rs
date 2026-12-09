//! Latin alphabet primary weights, language tailorings, accent secondary ranks, and common
//! NFD base+mark compositions for [`super::fallback`].

/// Language-specific primary alphabet tailorings derived from a BCP 47 primary subtag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lang {
    Root,
    Turkish,
    Swedish,
    DanoNorw,
    Spanish,
    Polish,
    Czech,
    SouthSlavic,
    Lithuanian,
    Latvian,
    Estonian,
    Hungarian,
    Icelandic,
}

impl Lang {
    pub(super) fn from_tag(tag: Option<&str>) -> Self {
        let Some(tag) = tag else {
            return Self::Root;
        };
        let primary = tag
            .split(['-', '_'])
            .next()
            .unwrap_or("");
        if primary.eq_ignore_ascii_case("tr") || primary.eq_ignore_ascii_case("az") {
            Self::Turkish
        } else if primary.eq_ignore_ascii_case("sv") || primary.eq_ignore_ascii_case("fi") {
            Self::Swedish
        } else if primary.eq_ignore_ascii_case("da")
            || primary.eq_ignore_ascii_case("nb")
            || primary.eq_ignore_ascii_case("nn")
            || primary.eq_ignore_ascii_case("no")
        {
            Self::DanoNorw
        } else if primary.eq_ignore_ascii_case("es") {
            Self::Spanish
        } else if primary.eq_ignore_ascii_case("pl") {
            Self::Polish
        } else if primary.eq_ignore_ascii_case("cs") || primary.eq_ignore_ascii_case("sk") {
            Self::Czech
        } else if primary.eq_ignore_ascii_case("hr")
            || primary.eq_ignore_ascii_case("sl")
            || primary.eq_ignore_ascii_case("bs")
            || primary.eq_ignore_ascii_case("sr")
        {
            Self::SouthSlavic
        } else if primary.eq_ignore_ascii_case("lt") {
            Self::Lithuanian
        } else if primary.eq_ignore_ascii_case("lv") {
            Self::Latvian
        } else if primary.eq_ignore_ascii_case("et") {
            Self::Estonian
        } else if primary.eq_ignore_ascii_case("hu") {
            Self::Hungarian
        } else if primary.eq_ignore_ascii_case("is") {
            Self::Icelandic
        } else {
            Self::Root
        }
    }
}

/// Secondary weights ordered like UCA (acute < grave < breve < circumflex < caron < ring <
/// diaeresis < double acute < tilde < dot above < cedilla < ogonek < macron < ...).
const SEC_ACUTE: u16 = 1;
const SEC_GRAVE: u16 = 2;
const SEC_BREVE: u16 = 3;
const SEC_CIRCUMFLEX: u16 = 4;
const SEC_CARON: u16 = 5;
const SEC_RING: u16 = 6;
const SEC_DIAERESIS: u16 = 7;
const SEC_DOUBLE_ACUTE: u16 = 8;
const SEC_TILDE: u16 = 9;
const SEC_DOT_ABOVE: u16 = 10;
const SEC_CEDILLA: u16 = 11;
const SEC_OGONEK: u16 = 12;
const SEC_MACRON: u16 = 13;
const SEC_COMMA_BELOW: u16 = 14;
const SEC_DOT_BELOW: u16 = 15;
const SEC_HOOK_ABOVE: u16 = 16;
const SEC_HORN: u16 = 17;
const SEC_STROKE: u16 = 18;
const SEC_DOTLESS: u16 = 19;
const SEC_LIGATURE: u16 = 20;
const SEC_VARIANT: u16 = 21;

pub(super) fn mark_rank(c: char) -> u16 {
    match c {
        '\u{0301}' => SEC_ACUTE,
        '\u{0300}' => SEC_GRAVE,
        '\u{0306}' => SEC_BREVE,
        '\u{0302}' => SEC_CIRCUMFLEX,
        '\u{030C}' => SEC_CARON,
        '\u{030A}' => SEC_RING,
        '\u{0308}' => SEC_DIAERESIS,
        '\u{030B}' => SEC_DOUBLE_ACUTE,
        '\u{0303}' => SEC_TILDE,
        '\u{0307}' => SEC_DOT_ABOVE,
        '\u{0327}' => SEC_CEDILLA,
        '\u{0328}' => SEC_OGONEK,
        '\u{0304}' => SEC_MACRON,
        '\u{0326}' => SEC_COMMA_BELOW,
        '\u{0323}' => SEC_DOT_BELOW,
        '\u{0309}' => SEC_HOOK_ABOVE,
        '\u{031B}' => SEC_HORN,
        '\u{0335}' | '\u{0337}' | '\u{0338}' => SEC_STROKE,
        '\u{0300}'..='\u{036F}' => 32 + (c as u16 - 0x0300),
        _ => 0,
    }
}

pub(super) fn compose_latin(base: char, mark: char) -> Option<char> {
    if base == 'I' && mark == '\u{0307}' {
        return Some('İ');
    }
    match (base.to_ascii_lowercase(), mark) {
        ('a', '\u{0300}') => Some('à'),
        ('a', '\u{0301}') => Some('á'),
        ('a', '\u{0302}') => Some('â'),
        ('a', '\u{0303}') => Some('ã'),
        ('a', '\u{0308}') => Some('ä'),
        ('a', '\u{030A}') => Some('å'),
        ('a', '\u{0328}') => Some('ą'),
        ('c', '\u{0301}') => Some('ć'),
        ('c', '\u{030C}') => Some('č'),
        ('c', '\u{0327}') => Some('ç'),
        ('d', '\u{030C}') => Some('ď'),
        ('e', '\u{0300}') => Some('è'),
        ('e', '\u{0301}') => Some('é'),
        ('e', '\u{0302}') => Some('ê'),
        ('e', '\u{0308}') => Some('ë'),
        ('e', '\u{030C}') => Some('ě'),
        ('e', '\u{0328}') => Some('ę'),
        ('g', '\u{0306}') => Some('ğ'),
        ('g', '\u{0327}') => Some('ģ'),
        ('i', '\u{0300}') => Some('ì'),
        ('i', '\u{0301}') => Some('í'),
        ('i', '\u{0302}') => Some('î'),
        ('i', '\u{0308}') => Some('ï'),
        ('k', '\u{0327}') => Some('ķ'),
        ('l', '\u{0327}') => Some('ļ'),
        ('n', '\u{0301}') => Some('ń'),
        ('n', '\u{0303}') => Some('ñ'),
        ('n', '\u{030C}') => Some('ň'),
        ('n', '\u{0327}') => Some('ņ'),
        ('o', '\u{0300}') => Some('ò'),
        ('o', '\u{0301}') => Some('ó'),
        ('o', '\u{0302}') => Some('ô'),
        ('o', '\u{0303}') => Some('õ'),
        ('o', '\u{0308}') => Some('ö'),
        ('o', '\u{030B}') => Some('ő'),
        ('r', '\u{030C}') => Some('ř'),
        ('s', '\u{0301}') => Some('ś'),
        ('s', '\u{030C}') => Some('š'),
        ('s', '\u{0326}') => Some('ș'),
        ('s', '\u{0327}') => Some('ş'),
        ('t', '\u{030C}') => Some('ť'),
        ('t', '\u{0326}') => Some('ț'),
        ('u', '\u{0300}') => Some('ù'),
        ('u', '\u{0301}') => Some('ú'),
        ('u', '\u{0302}') => Some('û'),
        ('u', '\u{0308}') => Some('ü'),
        ('u', '\u{030A}') => Some('ů'),
        ('u', '\u{030B}') => Some('ű'),
        ('y', '\u{0301}') => Some('ý'),
        ('y', '\u{0308}') => Some('ÿ'),
        ('z', '\u{0301}') => Some('ź'),
        ('z', '\u{0307}') => Some('ż'),
        ('z', '\u{030C}') => Some('ž'),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Latin base weights & language tailorings
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) enum LatinMap {
    None,
    Single(u16, u16),
    Pair(u16, u16, u16),
}

#[inline]
const fn base(letter: u8) -> u16 {
    (letter - b'a' + 1) as u16 * 16
}

pub(super) fn map_latin(c: char, lang: Lang) -> LatinMap {
    // Language-specific primary alphabet tailorings first.
    match (lang, c) {
        (Lang::Turkish, 'Ç' | 'ç') => return LatinMap::Single(base(b'c') + 4, 0),
        (Lang::Turkish, 'Ğ' | 'ğ') => return LatinMap::Single(base(b'g') + 4, 0),
        (Lang::Turkish, 'I' | 'ı') => return LatinMap::Single(base(b'i') - 4, 0),
        (Lang::Turkish, 'İ' | 'i') => return LatinMap::Single(base(b'i'), 0),
        (Lang::Turkish, 'Ö' | 'ö') => return LatinMap::Single(base(b'o') + 4, 0),
        (Lang::Turkish, 'Ş' | 'ş') => return LatinMap::Single(base(b's') + 4, 0),
        (Lang::Turkish, 'Ü' | 'ü') => return LatinMap::Single(base(b'u') + 4, 0),

        (Lang::Swedish, 'Å' | 'å') => return LatinMap::Single(base(b'z') + 16, 0),
        (Lang::Swedish, 'Ä' | 'ä') => return LatinMap::Single(base(b'z') + 32, 0),
        (Lang::Swedish, 'Æ' | 'æ') => return LatinMap::Single(base(b'z') + 32, SEC_LIGATURE),
        (Lang::Swedish, 'Ö' | 'ö') => return LatinMap::Single(base(b'z') + 48, 0),
        (Lang::Swedish, 'Ø' | 'ø') => return LatinMap::Single(base(b'z') + 48, SEC_STROKE),
        (Lang::Swedish, 'Ü' | 'ü') => return LatinMap::Single(base(b'y'), SEC_DIAERESIS),

        (Lang::DanoNorw, 'Æ' | 'æ') => return LatinMap::Single(base(b'z') + 16, 0),
        (Lang::DanoNorw, 'Ä' | 'ä') => return LatinMap::Single(base(b'z') + 16, SEC_DIAERESIS),
        (Lang::DanoNorw, 'Ø' | 'ø') => return LatinMap::Single(base(b'z') + 32, 0),
        (Lang::DanoNorw, 'Ö' | 'ö') => return LatinMap::Single(base(b'z') + 32, SEC_DIAERESIS),
        (Lang::DanoNorw, 'Å' | 'å') => return LatinMap::Single(base(b'z') + 48, 0),

        (Lang::Spanish, 'Ñ' | 'ñ') => return LatinMap::Single(base(b'n') + 4, 0),

        (Lang::Polish, 'Ą' | 'ą') => return LatinMap::Single(base(b'a') + 4, 0),
        (Lang::Polish, 'Ć' | 'ć') => return LatinMap::Single(base(b'c') + 4, 0),
        (Lang::Polish, 'Ę' | 'ę') => return LatinMap::Single(base(b'e') + 4, 0),
        (Lang::Polish, 'Ł' | 'ł') => return LatinMap::Single(base(b'l') + 4, 0),
        (Lang::Polish, 'Ń' | 'ń') => return LatinMap::Single(base(b'n') + 4, 0),
        (Lang::Polish, 'Ó' | 'ó') => return LatinMap::Single(base(b'o') + 4, 0),
        (Lang::Polish, 'Ś' | 'ś') => return LatinMap::Single(base(b's') + 4, 0),
        (Lang::Polish, 'Ź' | 'ź') => return LatinMap::Single(base(b'z') + 4, 0),
        (Lang::Polish, 'Ż' | 'ż') => return LatinMap::Single(base(b'z') + 8, 0),

        (Lang::Czech, 'Č' | 'č') => return LatinMap::Single(base(b'c') + 4, 0),
        (Lang::Czech, 'Ř' | 'ř') => return LatinMap::Single(base(b'r') + 4, 0),
        (Lang::Czech, 'Š' | 'š') => return LatinMap::Single(base(b's') + 4, 0),
        (Lang::Czech, 'Ž' | 'ž') => return LatinMap::Single(base(b'z') + 4, 0),

        (Lang::SouthSlavic, 'Č' | 'č') => return LatinMap::Single(base(b'c') + 4, 0),
        (Lang::SouthSlavic, 'Ć' | 'ć') => return LatinMap::Single(base(b'c') + 8, 0),
        (Lang::SouthSlavic, 'Đ' | 'đ') => return LatinMap::Single(base(b'd') + 4, 0),
        (Lang::SouthSlavic, 'Š' | 'š') => return LatinMap::Single(base(b's') + 4, 0),
        (Lang::SouthSlavic, 'Ž' | 'ž') => return LatinMap::Single(base(b'z') + 4, 0),

        (Lang::Lithuanian, 'Č' | 'č') => return LatinMap::Single(base(b'c') + 4, 0),
        (Lang::Lithuanian, 'Š' | 'š') => return LatinMap::Single(base(b's') + 4, 0),
        (Lang::Lithuanian, 'Ž' | 'ž') => return LatinMap::Single(base(b'z') + 4, 0),

        (Lang::Latvian, 'Č' | 'č') => return LatinMap::Single(base(b'c') + 4, 0),
        (Lang::Latvian, 'Ģ' | 'ģ') => return LatinMap::Single(base(b'g') + 4, 0),
        (Lang::Latvian, 'Ķ' | 'ķ') => return LatinMap::Single(base(b'k') + 4, 0),
        (Lang::Latvian, 'Ļ' | 'ļ') => return LatinMap::Single(base(b'l') + 4, 0),
        (Lang::Latvian, 'Ņ' | 'ņ') => return LatinMap::Single(base(b'n') + 4, 0),
        (Lang::Latvian, 'Š' | 'š') => return LatinMap::Single(base(b's') + 4, 0),
        (Lang::Latvian, 'Ž' | 'ž') => return LatinMap::Single(base(b'z') + 4, 0),

        // Estonian places `s < š < z < ž < t` and `w < õ < ä < ö < ü < x`.
        (Lang::Estonian, 'Š' | 'š') => return LatinMap::Single(base(b's') + 2, 0),
        (Lang::Estonian, 'Z' | 'z') => return LatinMap::Single(base(b's') + 4, 0),
        (Lang::Estonian, 'Ž' | 'ž') => return LatinMap::Single(base(b's') + 6, 0),
        (Lang::Estonian, 'Õ' | 'õ') => return LatinMap::Single(base(b'w') + 2, 0),
        (Lang::Estonian, 'Ä' | 'ä') => return LatinMap::Single(base(b'w') + 4, 0),
        (Lang::Estonian, 'Ö' | 'ö') => return LatinMap::Single(base(b'w') + 6, 0),
        (Lang::Estonian, 'Ü' | 'ü') => return LatinMap::Single(base(b'w') + 8, 0),

        (Lang::Hungarian, 'Ö' | 'ö') => return LatinMap::Single(base(b'o') + 4, 0),
        (Lang::Hungarian, 'Ő' | 'ő') => return LatinMap::Single(base(b'o') + 4, SEC_DOUBLE_ACUTE),
        (Lang::Hungarian, 'Ü' | 'ü') => return LatinMap::Single(base(b'u') + 4, 0),
        (Lang::Hungarian, 'Ű' | 'ű') => return LatinMap::Single(base(b'u') + 4, SEC_DOUBLE_ACUTE),

        (Lang::Icelandic, 'Ð' | 'ð') => return LatinMap::Single(base(b'd') + 4, 0),
        (Lang::Icelandic, 'Þ' | 'þ') => return LatinMap::Single(base(b'z') + 16, 0),
        (Lang::Icelandic, 'Æ' | 'æ') => return LatinMap::Single(base(b'z') + 32, 0),
        (Lang::Icelandic, 'Ö' | 'ö') => return LatinMap::Single(base(b'z') + 48, 0),
        (Lang::Icelandic, 'Ø' | 'ø') => return LatinMap::Single(base(b'z') + 48, SEC_STROKE),

        _ => {}
    }

    if c.is_ascii_alphabetic() {
        return LatinMap::Single(base(c.to_ascii_lowercase() as u8), 0);
    }

    // Root Latin-1 Supplement, Latin Extended-A, common Latin Extended-B, and Vietnamese.
    let single = |letter: u8, sec: u16| LatinMap::Single(base(letter), sec);
    match c {
        // Latin-1 Supplement (U+00C0..=U+00FF)
        'À' | 'à' => single(b'a', SEC_GRAVE),
        'Á' | 'á' => single(b'a', SEC_ACUTE),
        'Â' | 'â' => single(b'a', SEC_CIRCUMFLEX),
        'Ã' | 'ã' => single(b'a', SEC_TILDE),
        'Ä' | 'ä' => single(b'a', SEC_DIAERESIS),
        'Å' | 'å' => single(b'a', SEC_RING),
        'Æ' | 'æ' => LatinMap::Pair(base(b'a'), base(b'e'), SEC_LIGATURE),
        'Ç' | 'ç' => single(b'c', SEC_CEDILLA),
        'È' | 'è' => single(b'e', SEC_GRAVE),
        'É' | 'é' => single(b'e', SEC_ACUTE),
        'Ê' | 'ê' => single(b'e', SEC_CIRCUMFLEX),
        'Ë' | 'ë' => single(b'e', SEC_DIAERESIS),
        'Ì' | 'ì' => single(b'i', SEC_GRAVE),
        'Í' | 'í' => single(b'i', SEC_ACUTE),
        'Î' | 'î' => single(b'i', SEC_CIRCUMFLEX),
        'Ï' | 'ï' => single(b'i', SEC_DIAERESIS),
        'Ð' | 'ð' => single(b'd', SEC_STROKE),
        'Ñ' | 'ñ' => single(b'n', SEC_TILDE),
        'Ò' | 'ò' => single(b'o', SEC_GRAVE),
        'Ó' | 'ó' => single(b'o', SEC_ACUTE),
        'Ô' | 'ô' => single(b'o', SEC_CIRCUMFLEX),
        'Õ' | 'õ' => single(b'o', SEC_TILDE),
        'Ö' | 'ö' => single(b'o', SEC_DIAERESIS),
        'Ø' | 'ø' => single(b'o', SEC_STROKE),
        'Ù' | 'ù' => single(b'u', SEC_GRAVE),
        'Ú' | 'ú' => single(b'u', SEC_ACUTE),
        'Û' | 'û' => single(b'u', SEC_CIRCUMFLEX),
        'Ü' | 'ü' => single(b'u', SEC_DIAERESIS),
        'Ý' | 'ý' => single(b'y', SEC_ACUTE),
        'Þ' | 'þ' => LatinMap::Pair(base(b't'), base(b'h'), SEC_LIGATURE),
        'ß' | 'ẞ' => LatinMap::Pair(base(b's'), base(b's'), SEC_LIGATURE),
        'ÿ' | 'Ÿ' => single(b'y', SEC_DIAERESIS),

        // Latin Extended-A (U+0100..=U+017F)
        'Ā' | 'ā' => single(b'a', SEC_MACRON),
        'Ă' | 'ă' => single(b'a', SEC_BREVE),
        'Ą' | 'ą' => single(b'a', SEC_OGONEK),
        'Ć' | 'ć' => single(b'c', SEC_ACUTE),
        'Ĉ' | 'ĉ' => single(b'c', SEC_CIRCUMFLEX),
        'Ċ' | 'ċ' => single(b'c', SEC_DOT_ABOVE),
        'Č' | 'č' => single(b'c', SEC_CARON),
        'Ď' | 'ď' => single(b'd', SEC_CARON),
        'Đ' | 'đ' => single(b'd', SEC_STROKE),
        'Ē' | 'ē' => single(b'e', SEC_MACRON),
        'Ĕ' | 'ĕ' => single(b'e', SEC_BREVE),
        'Ė' | 'ė' => single(b'e', SEC_DOT_ABOVE),
        'Ę' | 'ę' => single(b'e', SEC_OGONEK),
        'Ě' | 'ě' => single(b'e', SEC_CARON),
        'Ĝ' | 'ĝ' => single(b'g', SEC_CIRCUMFLEX),
        'Ğ' | 'ğ' => single(b'g', SEC_BREVE),
        'Ġ' | 'ġ' => single(b'g', SEC_DOT_ABOVE),
        'Ģ' | 'ģ' => single(b'g', SEC_CEDILLA),
        'Ĥ' | 'ĥ' => single(b'h', SEC_CIRCUMFLEX),
        'Ħ' | 'ħ' => single(b'h', SEC_STROKE),
        'Ĩ' | 'ĩ' => single(b'i', SEC_TILDE),
        'Ī' | 'ī' => single(b'i', SEC_MACRON),
        'Ĭ' | 'ĭ' => single(b'i', SEC_BREVE),
        'Į' | 'į' => single(b'i', SEC_OGONEK),
        'İ' => single(b'i', SEC_DOT_ABOVE),
        'ı' => single(b'i', SEC_DOTLESS),
        'Ĳ' | 'ĳ' => LatinMap::Pair(base(b'i'), base(b'j'), SEC_LIGATURE),
        'Ĵ' | 'ĵ' => single(b'j', SEC_CIRCUMFLEX),
        'Ķ' | 'ķ' => single(b'k', SEC_CEDILLA),
        'ĸ' => single(b'k', SEC_VARIANT),
        'Ĺ' | 'ĺ' => single(b'l', SEC_ACUTE),
        'Ļ' | 'ļ' => single(b'l', SEC_CEDILLA),
        'Ľ' | 'ľ' => single(b'l', SEC_CARON),
        'Ŀ' | 'ŀ' => single(b'l', SEC_DOT_ABOVE),
        'Ł' | 'ł' => single(b'l', SEC_STROKE),
        'Ń' | 'ń' => single(b'n', SEC_ACUTE),
        'Ņ' | 'ņ' => single(b'n', SEC_CEDILLA),
        'Ň' | 'ň' => single(b'n', SEC_CARON),
        'ŉ' => single(b'n', SEC_VARIANT),
        'Ŋ' | 'ŋ' => single(b'n', SEC_VARIANT + 1),
        'Ō' | 'ō' => single(b'o', SEC_MACRON),
        'Ŏ' | 'ŏ' => single(b'o', SEC_BREVE),
        'Ő' | 'ő' => single(b'o', SEC_DOUBLE_ACUTE),
        'Œ' | 'œ' => LatinMap::Pair(base(b'o'), base(b'e'), SEC_LIGATURE),
        'Ŕ' | 'ŕ' => single(b'r', SEC_ACUTE),
        'Ŗ' | 'ŗ' => single(b'r', SEC_CEDILLA),
        'Ř' | 'ř' => single(b'r', SEC_CARON),
        'Ś' | 'ś' => single(b's', SEC_ACUTE),
        'Ŝ' | 'ŝ' => single(b's', SEC_CIRCUMFLEX),
        'Ş' | 'ş' => single(b's', SEC_CEDILLA),
        'Š' | 'š' => single(b's', SEC_CARON),
        'Ţ' | 'ţ' => single(b't', SEC_CEDILLA),
        'Ť' | 'ť' => single(b't', SEC_CARON),
        'Ŧ' | 'ŧ' => single(b't', SEC_STROKE),
        'Ũ' | 'ũ' => single(b'u', SEC_TILDE),
        'Ū' | 'ū' => single(b'u', SEC_MACRON),
        'Ŭ' | 'ŭ' => single(b'u', SEC_BREVE),
        'Ů' | 'ů' => single(b'u', SEC_RING),
        'Ű' | 'ű' => single(b'u', SEC_DOUBLE_ACUTE),
        'Ų' | 'ų' => single(b'u', SEC_OGONEK),
        'Ŵ' | 'ŵ' => single(b'w', SEC_CIRCUMFLEX),
        'Ŷ' | 'ŷ' => single(b'y', SEC_CIRCUMFLEX),
        'Ź' | 'ź' => single(b'z', SEC_ACUTE),
        'Ż' | 'ż' => single(b'z', SEC_DOT_ABOVE),
        'Ž' | 'ž' => single(b'z', SEC_CARON),
        'ſ' => single(b's', SEC_VARIANT),

        // Common Latin Extended-B (Romanian, Vietnamese horns, Pinyin carons)
        'Ơ' | 'ơ' => single(b'o', SEC_HORN),
        'Ư' | 'ư' => single(b'u', SEC_HORN),
        'Ǎ' | 'ǎ' => single(b'a', SEC_CARON),
        'Ǐ' | 'ǐ' => single(b'i', SEC_CARON),
        'Ǒ' | 'ǒ' => single(b'o', SEC_CARON),
        'Ǔ' | 'ǔ' => single(b'u', SEC_CARON),
        'Ș' | 'ș' => single(b's', SEC_COMMA_BELOW),
        'Ț' | 'ț' => single(b't', SEC_COMMA_BELOW),

        // Latin Extended Additional — Vietnamese precomposed vowels (upper/lower adjacent pairs)
        '\u{1EA0}'..='\u{1EB7}' => single(b'a', 200 + ((c as u16 - 0x1EA0) / 2)),
        '\u{1EB8}'..='\u{1EC7}' => single(b'e', 200 + ((c as u16 - 0x1EB8) / 2)),
        '\u{1EC8}'..='\u{1ECB}' => single(b'i', 200 + ((c as u16 - 0x1EC8) / 2)),
        '\u{1ECC}'..='\u{1EE3}' => single(b'o', 200 + ((c as u16 - 0x1ECC) / 2)),
        '\u{1EE4}'..='\u{1EF1}' => single(b'u', 200 + ((c as u16 - 0x1EE4) / 2)),
        '\u{1EF2}'..='\u{1EF9}' => single(b'y', 200 + ((c as u16 - 0x1EF2) / 2)),

        _ => LatinMap::None,
    }
}
