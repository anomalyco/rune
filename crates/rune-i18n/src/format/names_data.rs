//! Compact CLDR month, weekday, day-period, and date-layout tables for native and non-browser
//! targets (`0 B` on browser `wasm32-unknown-unknown`, which delegates to `Intl.DateTimeFormat`).
//!
//! All 36 locale entries store pointer-free `u16` byte spans into [`NAMES_POOL`] so the table lives
//! entirely in read-only `.rodata` with zero dynamic pointer relocations.

#![forbid(unsafe_code)]

use rune_core::NameWidth;

/// Locale date-composition layout for non-numeric CLDR skeletons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DateLayout {
    /// `March 3, 2026` / `Tue, Mar 3` / `Tuesday, March 3, 2026`
    EnUs,
    /// `3 March 2026` / `Tue, 3 Mar` / `Tuesday, 3 March 2026`
    EnGb,
    /// `3. März 2026` / `Di., 3. März` / `Dienstag, 3. März 2026`
    DotDay,
    /// `3 mars 2026` / `mar. 3 mars` / `mardi 3 mars 2026`
    DayMonthYear,
    /// `3 de marzo de 2026` / `mar, 3 mar` / `martes, 3 de marzo de 2026`
    DeConnector,
    /// `2026年3月3日` / `3月3日(火)` / `2026年3月3日火曜日`
    JaCjk,
    /// `2026年3月3日` / `3月3日周二` / `2026年3月3日星期二`
    ZhCjk,
    /// `2026년 3월 3일` / `3월 3일 (화)` / `2026년 3월 3일 화요일`
    KoCjk,
    /// `2026. március 3.` / `márc. 3., K` / `2026. március 3., kedd`
    HuDot,
    /// `2026 m. kovo 3 d.` / `03-03, an` / `2026 m. kovo 3 d., antradienis`
    LtYear,
    /// `3 marca 2026` / `wt., 3 mar` / `wtorek, 3 marca 2026`
    CommaWeekdayDmy,
}

/// Inclusive-exclusive UTF-8 byte span into [`NAMES_POOL`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span(u16, u16);

/// Sentinel for an absent optional field, distinct from `Some("")` (`Span(0, 0)`).
const NONE_SPAN: Span = Span(u16::MAX, u16::MAX);

#[inline]
fn pool_str(span: Span) -> &'static str {
    &NAMES_POOL[usize::from(span.0)..usize::from(span.1)]
}

/// Compact `|`-delimited CLDR calendar names for one language, backed by [`NAMES_POOL`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LocaleNames {
    months_wide: Span,
    months_format: Span,
    months_abbr: Span,
    months_narrow: Span,
    weekdays_wide: Span,
    weekdays_abbr: Span,
    weekdays_short: Span,
    weekdays_narrow: Span,
    am: Span,
    pm: Span,
    layout: DateLayout,
    pub(super) period_before_time: bool,
}

impl LocaleNames {
    #[inline]
    pub(super) fn months_wide(&self) -> &'static str {
        pool_str(self.months_wide)
    }

    #[inline]
    pub(super) fn months_format(&self) -> Option<&'static str> {
        if self.months_format.0 == u16::MAX {
            None
        } else {
            Some(pool_str(self.months_format))
        }
    }

    #[inline]
    pub(super) fn months_abbr(&self) -> &'static str {
        pool_str(self.months_abbr)
    }

    #[inline]
    pub(super) fn weekdays_wide(&self) -> &'static str {
        pool_str(self.weekdays_wide)
    }

    #[inline]
    pub(super) fn weekdays_abbr(&self) -> &'static str {
        pool_str(self.weekdays_abbr)
    }

    #[inline]
    pub(super) fn weekdays_short(&self) -> &'static str {
        pool_str(self.weekdays_short)
    }

    #[inline]
    pub(super) fn am(&self) -> &'static str {
        pool_str(self.am)
    }

    #[inline]
    pub(super) fn pm(&self) -> &'static str {
        pool_str(self.pm)
    }

    pub(super) fn month_slice(&self, width: NameWidth) -> &'static str {
        match width {
            NameWidth::Wide => self.months_wide(),
            NameWidth::Abbreviated | NameWidth::Short => self.months_abbr(),
            NameWidth::Narrow => pool_str(self.months_narrow),
        }
    }

    pub(super) fn weekday_slice(&self, width: NameWidth) -> &'static str {
        match width {
            NameWidth::Wide => self.weekdays_wide(),
            NameWidth::Abbreviated => self.weekdays_abbr(),
            NameWidth::Short => self.weekdays_short(),
            NameWidth::Narrow => pool_str(self.weekdays_narrow),
        }
    }
}

/// Returns the `idx`-th `|`-delimited segment of `packed`, or `""` when out of range.
#[inline]
pub(super) fn pipe_nth(packed: &str, idx: usize) -> &str {
    packed.split('|').nth(idx).unwrap_or("")
}

pub(super) fn split_12(packed: &'static str) -> [&'static str; 12] {
    let mut out = [""; 12];
    for (slot, part) in out.iter_mut().zip(packed.split('|')) {
        *slot = part;
    }
    out
}

pub(super) fn split_7(packed: &'static str) -> [&'static str; 7] {
    let mut out = [""; 7];
    for (slot, part) in out.iter_mut().zip(packed.split('|')) {
        *slot = part;
    }
    out
}

/// Stack-allocated lowercase ASCII BCP 47 subtag (up to 8 bytes).
///
/// Subtags longer than 8 bytes or containing non-ASCII bytes are marked invalid (`u8::MAX`) so
/// they never allocate and never match a table key by truncation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NormSubtag {
    buf: [u8; 8],
    len: u8,
}

impl NormSubtag {
    const EMPTY: Self = Self {
        buf: [0; 8],
        len: 0,
    };
    const INVALID: Self = Self {
        buf: [0; 8],
        len: u8::MAX,
    };

    fn from_ascii_lower(raw: &str) -> Self {
        let bytes = raw.as_bytes();
        if bytes.len() > 8 || !bytes.is_ascii() {
            return Self::INVALID;
        }
        let mut buf = [0u8; 8];
        for (dst, &src) in buf.iter_mut().zip(bytes) {
            *dst = src.to_ascii_lowercase();
        }
        Self {
            buf,
            len: bytes.len() as u8,
        }
    }

    fn is_set(self) -> bool {
        self.len != 0
    }

    fn as_str(&self) -> &str {
        if usize::from(self.len) > self.buf.len() {
            return "";
        }
        core::str::from_utf8(&self.buf[..usize::from(self.len)]).unwrap_or("")
    }

    fn as_option(&self) -> Option<&str> {
        if self.len == 0 || usize::from(self.len) > self.buf.len() {
            None
        } else {
            Some(self.as_str())
        }
    }
}

/// Normalized `(language, script, region)` subtags extracted from a BCP 47 tag without allocating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NormSubtags {
    lang: NormSubtag,
    script: NormSubtag,
    region: NormSubtag,
}

impl NormSubtags {
    pub(super) fn lang(&self) -> &str {
        self.lang.as_str()
    }

    pub(super) fn script(&self) -> Option<&str> {
        self.script.as_option()
    }

    pub(super) fn region(&self) -> Option<&str> {
        self.region.as_option()
    }
}

pub(super) fn lookup(tag: &str) -> (&'static LocaleNames, DateLayout) {
    let norm = normalize_parts(tag);
    let lang = norm.lang();
    let script = norm.script();
    let region = norm.region();

    if lang == "zh" {
        let hant = matches!(script, Some("hant"))
            || matches!(region, Some("tw" | "hk" | "mo"));
        let entry = if hant { &ZH_HANT } else { &ZH };
        return (entry, entry.layout);
    }

    let entry = match lang {
        "en" => {
            let gb = matches!(
                region,
                Some(
                    "001" | "150" | "gb" | "au" | "nz" | "ie" | "in" | "sg" | "za" | "hk" | "ke"
                        | "ng"
                )
            );
            return (&EN, if gb { DateLayout::EnGb } else { DateLayout::EnUs });
        }
        "de" => &DE,
        "fr" => &FR,
        "es" => &ES,
        "it" => &IT,
        "pt" => &PT,
        "nl" => &NL,
        "pl" => &PL,
        "ru" => &RU,
        "uk" => &UK,
        "cs" => &CS,
        "sk" => &SK,
        "hr" => &HR,
        "sr" => &SR,
        "ro" => &RO,
        "hu" => &HU,
        "fi" => &FI,
        "sv" => &SV,
        "nb" | "nn" | "no" => &NB,
        "da" => &DA,
        "el" => &EL,
        "tr" => &TR,
        "ar" => &AR,
        "he" | "iw" => &HE,
        "hi" => &HI,
        "th" => &TH,
        "vi" => &VI,
        "id" | "in" => &ID,
        "ms" => &MS,
        "ja" => &JA,
        "ko" => &KO,
        "ca" => &CA,
        "bg" => &BG,
        "lt" => &LT,
        _ => &EN,
    };
    (entry, entry.layout)
}

pub(super) fn normalize_parts(tag: &str) -> NormSubtags {
    let head = tag.trim().split(['.', '@']).next().unwrap_or("");
    let mut parts = head.split(['-', '_']).filter(|s| !s.is_empty());
    let lang = NormSubtag::from_ascii_lower(parts.next().unwrap_or("en"));
    let mut script = NormSubtag::EMPTY;
    let mut region = NormSubtag::EMPTY;
    for part in parts {
        if part.len() == 1 {
            break;
        }
        if !script.is_set()
            && !region.is_set()
            && part.len() == 4
            && part.bytes().all(|b| b.is_ascii_alphabetic())
        {
            script = NormSubtag::from_ascii_lower(part);
        } else if !region.is_set()
            && ((part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()))
                || (part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit())))
        {
            region = NormSubtag::from_ascii_lower(part);
        }
    }
    NormSubtags {
        lang,
        script,
        region,
    }
}

/// Deduplicated UTF-8 string pool for all 36 locales (12781 B, 251 unique strings).
const NAMES_POOL: &str = concat!(
    "January|February|March|April|May|June|July|August|September|October|November|DecemberJan",
    "|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|DecJ|F|M|A|M|J|J|A|S|O|N|DSunday|Monday|Tuesday",
    "|Wednesday|Thursday|Friday|SaturdaySun|Mon|Tue|Wed|Thu|Fri|SatSu|Mo|Tu|We|Th|Fr|SaS|M|T|",
    "W|T|F|SAMPMJanuar|Februar|März|April|Mai|Juni|Juli|August|September|Oktober|November|De",
    "zemberJan.|Feb.|März|Apr.|Mai|Juni|Juli|Aug.|Sept.|Okt.|Nov.|Dez.Sonntag|Montag|Diensta",
    "g|Mittwoch|Donnerstag|Freitag|SamstagSo.|Mo.|Di.|Mi.|Do.|Fr.|Sa.So|Mo|Di|Mi|Do|Fr|SaS|M|",
    "D|M|D|F|Sjanvier|février|mars|avril|mai|juin|juillet|août|septembre|octobre|novembre|d",
    "écembrejanv.|févr.|mars|avr.|mai|juin|juil.|août|sept.|oct.|nov.|déc.dimanche|lundi|",
    "mardi|mercredi|jeudi|vendredi|samedidim.|lun.|mar.|mer.|jeu.|ven.|sam.di|lu|ma|me|je|ve|",
    "saD|L|M|M|J|V|Senero|febrero|marzo|abril|mayo|junio|julio|agosto|septiembre|octubre|novi",
    "embre|diciembreene|feb|mar|abr|may|jun|jul|ago|sept|oct|nov|dicE|F|M|A|M|J|J|A|S|O|N|Ddo",
    "mingo|lunes|martes|miércoles|jueves|viernes|sábadodom|lun|mar|mié|jue|vie|sábDO|LU|M",
    "A|MI|JU|VI|SAD|L|M|X|J|V|Sa. m.p. m.gennaio|febbraio|marzo|aprile|maggio|giugno|luglio|a",
    "gosto|settembre|ottobre|novembre|dicembregen|feb|mar|apr|mag|giu|lug|ago|set|ott|nov|dic",
    "G|F|M|A|M|G|L|A|S|O|N|Ddomenica|lunedì|martedì|mercoledì|giovedì|venerdì|sabatodom|",
    "lun|mar|mer|gio|ven|sabD|L|M|M|G|V|Sjaneiro|fevereiro|março|abril|maio|junho|julho|agos",
    "to|setembro|outubro|novembro|dezembrojan.|fev.|mar.|abr.|mai.|jun.|jul.|ago.|set.|out.|n",
    "ov.|dez.domingo|segunda-feira|terça-feira|quarta-feira|quinta-feira|sexta-feira|sábado",
    "dom.|seg.|ter.|qua.|qui.|sex.|sáb.D|S|T|Q|Q|S|Sjanuari|februari|maart|april|mei|juni|ju",
    "li|augustus|september|oktober|november|decemberjan|feb|mrt|apr|mei|jun|jul|aug|sep|okt|n",
    "ov|deczondag|maandag|dinsdag|woensdag|donderdag|vrijdag|zaterdagzo|ma|di|wo|do|vr|zaZ|M|",
    "D|W|D|V|Za.m.p.m.styczeń|luty|marzec|kwiecień|maj|czerwiec|lipiec|sierpień|wrzesień|",
    "październik|listopad|grudzieństy|lut|mar|kwi|maj|cze|lip|sie|wrz|paź|lis|gruS|L|M|K|M",
    "|C|L|S|W|P|L|Gniedziela|poniedziałek|wtorek|środa|czwartek|piątek|sobotaniedz.|pon.|w",
    "t.|śr.|czw.|pt.|sob.ndz|pon|wt|śr|czw|pt|sobN|P|W|Ś|C|P|Sstycznia|lutego|marca|kwietn",
    "ia|maja|czerwca|lipca|sierpnia|września|października|listopada|grudniaянварь|ф",
    "евраль|март|апрель|май|июнь|июль|август|сентябр",
    "ь|октябрь|ноябрь|декабрьянв.|февр.|мар.|апр.|май|и",
    "юн.|июл.|авг.|сент.|окт.|нояб.|дек.Я|Ф|М|А|М|И|И|А|С|О|",
    "Н|Двоскресенье|понедельник|вторник|среда|четве",
    "рг|пятница|субботавс|пн|вт|ср|чт|пт|сбВ|П|В|С|Ч|П|С",
    "января|февраля|марта|апреля|мая|июня|июля|авгус",
    "та|сентября|октября|ноября|декабрясічень|лютий|",
    "березень|квітень|травень|червень|липень|серпен",
    "ь|вересень|жовтень|листопад|груденьсіч.|лют.|бер",
    ".|квіт.|трав.|черв.|лип.|серп.|вер.|жовт.|лист.|груд.",
    "С|Л|Б|К|Т|Ч|Л|С|В|Ж|Л|Гнеділя|понеділок|вівторок|се",
    "реда|четвер|п’ятниця|суботанд|пн|вт|ср|чт|пт|сбН",
    "|П|В|С|Ч|П|Сдпппсічня|лютого|березня|квітня|травн",
    "я|червня|липня|серпня|вересня|жовтня|листопада|",
    "грудняleden|únor|březen|duben|květen|červen|červenec|srpen|září|říjen|li",
    "stopad|prosinecled|úno|bře|dub|kvě|čvn|čvc|srp|zář|říj|lis|pro1|2|3|4|5|6|7|8|9",
    "|10|11|12neděle|pondělí|úterý|středa|čtvrtek|pátek|sobotane|po|út|st|čt|pá|so",
    "N|P|Ú|S|Č|P|Sdop.odp.ledna|února|března|dubna|května|června|července|srpna|zář",
    "í|října|listopadu|prosincejanuár|február|marec|apríl|máj|jún|júl|august|septemb",
    "er|október|november|decemberjan|feb|mar|apr|máj|jún|júl|aug|sep|okt|nov|decj|f|m|a|m",
    "|j|j|a|s|o|n|dnedeľa|pondelok|utorok|streda|štvrtok|piatok|sobotane|po|ut|st|št|pi|so",
    "n|p|u|s|š|p|sjanuára|februára|marca|apríla|mája|júna|júla|augusta|septembra|októ",
    "bra|novembra|decembrasiječanj|veljača|ožujak|travanj|svibanj|lipanj|srpanj|kolovoz|ru",
    "jan|listopad|studeni|prosinacsij|velj|ožu|tra|svi|lip|srp|kol|ruj|lis|stu|pro1.|2.|3.|4",
    ".|5.|6.|7.|8.|9.|10.|11.|12.nedjelja|ponedjeljak|utorak|srijeda|četvrtak|petak|subotane",
    "d|pon|uto|sri|čet|pet|subN|P|U|S|Č|P|Ssiječnja|veljače|ožujka|travnja|svibnja|lipnj",
    "a|srpnja|kolovoza|rujna|listopada|studenoga|prosincaјануар|фебруар|март",
    "|април|мај|јун|јул|август|септембар|октобар|нове",
    "мбар|децембарјан|феб|мар|апр|мај|јун|јул|авг|сеп|",
    "окт|нов|децј|ф|м|а|м|ј|ј|а|с|о|н|днедеља|понедељак|",
    "уторак|среда|четвртак|петак|суботанед|пон|уто|с",
    "ре|чет|пет|субне|по|ут|ср|че|пе|сун|п|у|с|ч|п|сianuarie|",
    "februarie|martie|aprilie|mai|iunie|iulie|august|septembrie|octombrie|noiembrie|decembrie",
    "ian.|feb.|mar.|apr.|mai|iun.|iul.|aug.|sept.|oct.|nov.|dec.I|F|M|A|M|I|I|A|S|O|N|Ddumini",
    "că|luni|marți|miercuri|joi|vineri|sâmbătădum.|lun.|mar.|mie.|joi|vin.|sâm.du.|lu.|",
    "ma.|mi.|joi|vi.|sâ.január|február|március|április|május|június|július|augusztus|",
    "szeptember|október|november|decemberjan.|febr.|márc.|ápr.|máj.|jún.|júl.|aug.|szep",
    "t.|okt.|nov.|dec.J|F|M|Á|M|J|J|A|Sz|O|N|Dvasárnap|hétfő|kedd|szerda|csütörtök|pé",
    "ntek|szombatV|H|K|Sze|Cs|P|SzoV|H|K|Sz|Cs|P|Szde.du.tammikuu|helmikuu|maaliskuu|huhtikuu",
    "|toukokuu|kesäkuu|heinäkuu|elokuu|syyskuu|lokakuu|marraskuu|joulukuutammi|helmi|maalis",
    "|huhti|touko|kesä|heinä|elo|syys|loka|marras|jouluT|H|M|H|T|K|H|E|S|L|M|Jsunnuntai|maa",
    "nantai|tiistai|keskiviikko|torstai|perjantai|lauantaisu|ma|ti|ke|to|pe|laS|M|T|K|T|P|Lap",
    ".ip.tammikuuta|helmikuuta|maaliskuuta|huhtikuuta|toukokuuta|kesäkuuta|heinäkuuta|eloku",
    "uta|syyskuuta|lokakuuta|marraskuuta|joulukuutajanuari|februari|mars|april|maj|juni|juli|",
    "augusti|september|oktober|november|decemberjan.|feb.|mars|apr.|maj|juni|juli|aug.|sep.|o",
    "kt.|nov.|dec.söndag|måndag|tisdag|onsdag|torsdag|fredag|lördagsön|mån|tis|ons|tors|",
    "fre|lörsö|må|ti|on|to|fr|löS|M|T|O|T|F|Lfmemjanuar|februar|mars|april|mai|juni|juli|",
    "august|september|oktober|november|desemberjan.|feb.|mar.|apr.|mai|jun.|jul.|aug.|sep.|ok",
    "t.|nov.|des.søndag|mandag|tirsdag|onsdag|torsdag|fredag|lørdagsøn.|man.|tir.|ons.|tor",
    ".|fre.|lør.sø.|ma.|ti.|on.|to.|fr.|lø.januar|februar|marts|april|maj|juni|juli|august",
    "|september|oktober|november|decemberjan.|feb.|mar.|apr.|maj|jun.|jul.|aug.|sep.|okt.|nov",
    ".|dec.sø|ma|ti|on|to|fr|løΙανουάριος|Φεβρουάριος|Μάρτιος|",
    "Απρίλιος|Μάιος|Ιούνιος|Ιούλιος|Αύγουστος|Σεπτέ",
    "μβριος|Οκτώβριος|Νοέμβριος|ΔεκέμβριοςΙαν|Φεβ|Μ",
    "άρ|Απρ|Μάι|Ιούν|Ιούλ|Αύγ|Σεπ|Οκτ|Νοέ|ΔεκΙ|Φ|Μ|Α|Μ|Ι",
    "|Ι|Α|Σ|Ο|Ν|ΔΚυριακή|Δευτέρα|Τρίτη|Τετάρτη|Πέμπτη|",
    "Παρασκευή|ΣάββατοΚυρ|Δευ|Τρί|Τετ|Πέμ|Παρ|ΣάβΚυ|Δ",
    "ε|Τρ|Τε|Πέ|Πα|ΣάΚ|Δ|Τ|Τ|Π|Π|Σπ.μ.μ.μ.Ιανουαρίου|Φεβρ",
    "ουαρίου|Μαρτίου|Απριλίου|Μαΐου|Ιουνίου|Ιουλίου|",
    "Αυγούστου|Σεπτεμβρίου|Οκτωβρίου|Νοεμβρίου|Δεκε",
    "μβρίουOcak|Şubat|Mart|Nisan|Mayıs|Haziran|Temmuz|Ağustos|Eylül|Ekim|Kasım|Ara",
    "lıkOca|Şub|Mar|Nis|May|Haz|Tem|Ağu|Eyl|Eki|Kas|AraO|Ş|M|N|M|H|T|A|E|E|K|APazar|Pazar",
    "tesi|Salı|Çarşamba|Perşembe|Cuma|CumartesiPaz|Pzt|Sal|Çar|Per|Cum|CmtPa|Pt|Sa|Ça|P",
    "e|Cu|CtP|P|S|Ç|P|C|CÖÖÖSيناير|فبراير|مارس|أبريل|مايو|يون",
    "يو|يوليو|أغسطس|سبتمبر|أكتوبر|نوفمبر|ديسمبري|ف|م|",
    "أ|و|ن|ل|غ|س|ك|ب|دالأحد|الاثنين|الثلاثاء|الأربعاء|ا",
    "لخميس|الجمعة|السبتأحد|اثنين|ثلاثاء|أربعاء|خميس|",
    "جمعة|سبتح|ن|ث|ر|خ|ج|سصمינואר|פברואר|מרץ|אפריל|מאי|",
    "יוני|יולי|אוגוסט|ספטמבר|אוקטובר|נובמבר|דצמברינו",
    "׳|פבר׳|מרץ|אפר׳|מאי|יוני|יולי|אוג׳|ספט׳|אוק׳|נוב׳",
    "|דצמ׳יום ראשון|יום שני|יום שלישי|יום רביעי|יום חמ",
    "ישי|יום שישי|יום שבתיום א׳|יום ב׳|יום ג׳|יום ד׳|יו",
    "ם ה׳|יום ו׳|שבתא׳|ב׳|ג׳|ד׳|ה׳|ו׳|ש׳לפנה״צאחה״צजन",
    "वरी|फ़रवरी|मार्च|अप्रैल|मई|जून|जु",
    "लाई|अगस्त|सितंबर|अक्तूबर|नवंबर|द",
    "िसंबरजन॰|फ़र॰|मार्च|अप्रैल|मई|जू",
    "न|जुल॰|अग॰|सित॰|अक्तू॰|नवं॰|दिस॰ज|",
    "फ़|मा|अ|म|जू|जु|अ|सि|अ|न|दिरविवार|सो",
    "मवार|मंगलवार|बुधवार|गुरुवार|शुक्",
    "रवार|शनिवाररवि|सोम|मंगल|बुध|गुरु|",
    "शुक्र|शनिर|सो|मं|बु|गु|शु|शampmมกราค",
    "ม|กุมภาพันธ์|มีนาคม|เมษายน|พฤษภา",
    "คม|มิถุนายน|กรกฎาคม|สิงหาคม|กันย",
    "ายน|ตุลาคม|พฤศจิกายน|ธันวาคมม.ค.|",
    "ก.พ.|มี.ค.|เม.ย.|พ.ค.|มิ.ย.|ก.ค.|ส.ค.|ก.ย.|ต.ค",
    ".|พ.ย.|ธ.ค.วันอาทิตย์|วันจันทร์|วัน",
    "อังคาร|วันพุธ|วันพฤหัสบดี|วันศุ",
    "กร์|วันเสาร์อา.|จ.|อ.|พ.|พฤ.|ศ.|ส.อา|จ|อ",
    "|พ|พฤ|ศ|สก่อนเที่ยงหลังเที่ยงTháng 1|",
    "Tháng 2|Tháng 3|Tháng 4|Tháng 5|Tháng 6|Tháng 7|Tháng 8|Tháng 9|Tháng 10|Tháng",
    " 11|Tháng 12Thg 1|Thg 2|Thg 3|Thg 4|Thg 5|Thg 6|Thg 7|Thg 8|Thg 9|Thg 10|Thg 11|Thg 12C",
    "hủ Nhật|Thứ Hai|Thứ Ba|Thứ Tư|Thứ Năm|Thứ Sáu|Thứ BảyCN|Th 2|Th 3|T",
    "h 4|Th 5|Th 6|Th 7CN|T2|T3|T4|T5|T6|T7SACHJanuari|Februari|Maret|April|Mei|Juni|Juli|Agu",
    "stus|September|Oktober|November|DesemberJan|Feb|Mar|Apr|Mei|Jun|Jul|Agu|Sep|Okt|Nov|DesM",
    "inggu|Senin|Selasa|Rabu|Kamis|Jumat|SabtuMin|Sen|Sel|Rab|Kam|Jum|SabM|S|S|R|K|J|SJanuari",
    "|Februari|Mac|April|Mei|Jun|Julai|Ogos|September|Oktober|November|DisemberJan|Feb|Mac|Ap",
    "r|Mei|Jun|Jul|Ogo|Sep|Okt|Nov|DisJ|F|M|A|M|J|J|O|S|O|N|DAhad|Isnin|Selasa|Rabu|Khamis|Ju",
    "maat|SabtuAhd|Isn|Sel|Rab|Kha|Jum|SabAh|Is|Se|Ra|Kh|Ju|SaA|I|S|R|K|J|SPGPTG1月|2月|3",
    "月|4月|5月|6月|7月|8月|9月|10月|11月|12月日曜日|月曜日|火曜日|水曜",
    "日|木曜日|金曜日|土曜日日|月|火|水|木|金|土午前午後1월|2월|3월|4",
    "월|5월|6월|7월|8월|9월|10월|11월|12월일요일|월요일|화요일|수요일|",
    "목요일|금요일|토요일일|월|화|수|목|금|토오전오후一月|二月|三月",
    "|四月|五月|六月|七月|八月|九月|十月|十一月|十二月星期日|星期一",
    "|星期二|星期三|星期四|星期五|星期六周日|周一|周二|周三|周四|周",
    "五|周六日|一|二|三|四|五|六上午下午週日|週一|週二|週三|週四|週",
    "五|週六gener|febrer|març|abril|maig|juny|juliol|agost|setembre|octubre|novembre|dese",
    "mbregen.|febr.|març|abr.|maig|juny|jul.|ag.|set.|oct.|nov.|des.GN|FB|MÇ|AB|MG|JN|JL|AG",
    "|ST|OC|NV|DSdiumenge|dilluns|dimarts|dimecres|dijous|divendres|dissabtedg.|dl.|dt.|dc.|d",
    "j.|dv.|ds.dg|dl|dt|dc|dj|dv|dsde gener|de febrer|de març|d’abril|de maig|de juny|de j",
    "uliol|d’agost|de setembre|d’octubre|de novembre|de desembreянуари|февруа",
    "ри|март|април|май|юни|юли|август|септември|октом",
    "ври|ноември|декемврияну|фев|март|апр|май|юни|юли",
    "|авг|сеп|окт|ное|декя|ф|м|а|м|ю|ю|а|с|о|н|днеделя|по",
    "неделник|вторник|сряда|четвъртък|петък|съботан|",
    "п|в|с|ч|п|спр.об.сл.об.sausis|vasaris|kovas|balandis|gegužė|birželis|li",
    "epa|rugpjūtis|rugsėjis|spalis|lapkritis|gruodissaus.|vas.|kov.|bal.|geg.|birž.|liep.|",
    "rugp.|rugs.|spal.|lapkr.|gruod.S|V|K|B|G|B|L|R|R|S|L|Gsekmadienis|pirmadienis|antradieni",
    "s|trečiadienis|ketvirtadienis|penktadienis|šeštadienissk|pr|an|tr|kt|pn|štSk|Pr|An|T",
    "r|Kt|Pn|ŠtS|P|A|T|K|P|Špriešpietpopietsausio|vasario|kovo|balandžio|gegužės|birže",
    "lio|liepos|rugpjūčio|rugsėjo|spalio|lapkričio|gruodžio",
);

static EN: LocaleNames = LocaleNames {
    months_wide: Span(0, 85), months_format: NONE_SPAN,
    months_abbr: Span(85, 132), months_narrow: Span(132, 155),
    weekdays_wide: Span(155, 211), weekdays_abbr: Span(211, 238),
    weekdays_short: Span(238, 258), weekdays_narrow: Span(258, 271),
    am: Span(271, 273), pm: Span(273, 275), layout: DateLayout::EnUs, period_before_time: false,
};
static DE: LocaleNames = LocaleNames {
    months_wide: Span(275, 358), months_format: NONE_SPAN,
    months_abbr: Span(358, 418), months_narrow: Span(132, 155),
    weekdays_wide: Span(418, 477), weekdays_abbr: Span(477, 504),
    weekdays_short: Span(504, 524), weekdays_narrow: Span(524, 537),
    am: Span(271, 273), pm: Span(273, 275), layout: DateLayout::DotDay, period_before_time: false,
};
static FR: LocaleNames = LocaleNames {
    months_wide: Span(537, 624), months_format: NONE_SPAN,
    months_abbr: Span(624, 689), months_narrow: Span(132, 155),
    weekdays_wide: Span(689, 740), weekdays_abbr: Span(740, 774),
    weekdays_short: Span(774, 794), weekdays_narrow: Span(794, 807),
    am: Span(271, 273), pm: Span(273, 275), layout: DateLayout::DayMonthYear, period_before_time: false,
};
static ES: LocaleNames = LocaleNames {
    months_wide: Span(807, 895), months_format: NONE_SPAN,
    months_abbr: Span(895, 943), months_narrow: Span(943, 966),
    weekdays_wide: Span(966, 1020), weekdays_abbr: Span(1020, 1049),
    weekdays_short: Span(1049, 1069), weekdays_narrow: Span(1069, 1082),
    am: Span(1082, 1087), pm: Span(1087, 1092), layout: DateLayout::DeConnector, period_before_time: false,
};
static IT: LocaleNames = LocaleNames {
    months_wide: Span(1092, 1185), months_format: NONE_SPAN,
    months_abbr: Span(1185, 1232), months_narrow: Span(1232, 1255),
    weekdays_wide: Span(1255, 1316), weekdays_abbr: Span(1316, 1343),
    weekdays_short: Span(1316, 1343), weekdays_narrow: Span(1343, 1356),
    am: Span(271, 273), pm: Span(273, 275), layout: DateLayout::DayMonthYear, period_before_time: false,
};
static PT: LocaleNames = LocaleNames {
    months_wide: Span(1356, 1445), months_format: NONE_SPAN,
    months_abbr: Span(1445, 1504), months_narrow: Span(132, 155),
    weekdays_wide: Span(1504, 1584), weekdays_abbr: Span(1584, 1619),
    weekdays_short: Span(1584, 1619), weekdays_narrow: Span(1619, 1632),
    am: Span(271, 273), pm: Span(273, 275), layout: DateLayout::DeConnector, period_before_time: false,
};
static NL: LocaleNames = LocaleNames {
    months_wide: Span(1632, 1719), months_format: NONE_SPAN,
    months_abbr: Span(1719, 1766), months_narrow: Span(132, 155),
    weekdays_wide: Span(1766, 1824), weekdays_abbr: Span(1824, 1844),
    weekdays_short: Span(1824, 1844), weekdays_narrow: Span(1844, 1857),
    am: Span(1857, 1861), pm: Span(1861, 1865), layout: DateLayout::DayMonthYear, period_before_time: false,
};
static PL: LocaleNames = LocaleNames {
    months_wide: Span(1865, 1967), months_format: Span(2172, 2272),
    months_abbr: Span(1967, 2015), months_narrow: Span(2015, 2038),
    weekdays_wide: Span(2038, 2099), weekdays_abbr: Span(2099, 2133),
    weekdays_short: Span(2133, 2158), weekdays_narrow: Span(2158, 2172),
    am: Span(271, 273), pm: Span(273, 275), layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};
static RU: LocaleNames = LocaleNames {
    months_wide: Span(2272, 2419), months_format: Span(2724, 2875),
    months_abbr: Span(2419, 2519), months_narrow: Span(2519, 2554),
    weekdays_wide: Span(2554, 2670), weekdays_abbr: Span(2670, 2704),
    weekdays_short: Span(2670, 2704), weekdays_narrow: Span(2704, 2724),
    am: Span(271, 273), pm: Span(273, 275), layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};
static UK: LocaleNames = LocaleNames {
    months_wide: Span(2875, 3052), months_format: Span(3363, 3524),
    months_abbr: Span(3052, 3161), months_narrow: Span(3161, 3196),
    weekdays_wide: Span(3196, 3301), weekdays_abbr: Span(3301, 3335),
    weekdays_short: Span(3301, 3335), weekdays_narrow: Span(3335, 3355),
    am: Span(3355, 3359), pm: Span(3359, 3363), layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};
static CS: LocaleNames = LocaleNames {
    months_wide: Span(3524, 3615), months_format: Span(3799, 3892),
    months_abbr: Span(3615, 3671), months_narrow: Span(3671, 3697),
    weekdays_wide: Span(3697, 3753), weekdays_abbr: Span(3753, 3776),
    weekdays_short: Span(3753, 3776), weekdays_narrow: Span(3776, 3791),
    am: Span(3791, 3795), pm: Span(3795, 3799), layout: DateLayout::DotDay, period_before_time: false,
};
static SK: LocaleNames = LocaleNames {
    months_wide: Span(3892, 3980), months_format: Span(4141, 4236),
    months_abbr: Span(3980, 4030), months_narrow: Span(4030, 4053),
    weekdays_wide: Span(4053, 4106), weekdays_abbr: Span(4106, 4127),
    weekdays_short: Span(4106, 4127), weekdays_narrow: Span(4127, 4141),
    am: Span(271, 273), pm: Span(273, 275), layout: DateLayout::DotDay, period_before_time: false,
};
static HR: LocaleNames = LocaleNames {
    months_wide: Span(4236, 4332), months_format: Span(4519, 4619),
    months_abbr: Span(4332, 4381), months_narrow: Span(4381, 4419),
    weekdays_wide: Span(4419, 4477), weekdays_abbr: Span(4477, 4505),
    weekdays_short: Span(4477, 4505), weekdays_narrow: Span(4505, 4519),
    am: Span(271, 273), pm: Span(273, 275), layout: DateLayout::DotDay, period_before_time: false,
};
static SR: LocaleNames = LocaleNames {
    months_wide: Span(4619, 4768), months_format: NONE_SPAN,
    months_abbr: Span(4768, 4851), months_narrow: Span(4851, 4886),
    weekdays_wide: Span(4886, 4982), weekdays_abbr: Span(4982, 5030),
    weekdays_short: Span(5030, 5064), weekdays_narrow: Span(5064, 5084),
    am: Span(271, 273), pm: Span(273, 275), layout: DateLayout::DotDay, period_before_time: false,
};
static RO: LocaleNames = LocaleNames {
    months_wide: Span(5084, 5181), months_format: NONE_SPAN,
    months_abbr: Span(5181, 5240), months_narrow: Span(5240, 5263),
    weekdays_wide: Span(5263, 5315), weekdays_abbr: Span(5315, 5349),
    weekdays_short: Span(5349, 5377), weekdays_narrow: Span(794, 807),
    am: Span(1857, 1861), pm: Span(1861, 1865), layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};
static HU: LocaleNames = LocaleNames {
    months_wide: Span(5377, 5482), months_format: NONE_SPAN,
    months_abbr: Span(5482, 5550), months_narrow: Span(5550, 5575),
    weekdays_wide: Span(5575, 5633), weekdays_abbr: Span(5633, 5651),
    weekdays_short: Span(5633, 5651), weekdays_narrow: Span(5651, 5667),
    am: Span(5667, 5670), pm: Span(5670, 5673), layout: DateLayout::HuDot, period_before_time: true,
};
static FI: LocaleNames = LocaleNames {
    months_wide: Span(5673, 5779), months_format: Span(5977, 6107),
    months_abbr: Span(5779, 5849), months_narrow: Span(5849, 5872),
    weekdays_wide: Span(5872, 5938), weekdays_abbr: Span(5938, 5958),
    weekdays_short: Span(5938, 5958), weekdays_narrow: Span(5958, 5971),
    am: Span(5971, 5974), pm: Span(5974, 5977), layout: DateLayout::DotDay, period_before_time: false,
};
static SV: LocaleNames = LocaleNames {
    months_wide: Span(6107, 6192), months_format: NONE_SPAN,
    months_abbr: Span(6192, 6250), months_narrow: Span(132, 155),
    weekdays_wide: Span(6250, 6302), weekdays_abbr: Span(6302, 6333),
    weekdays_short: Span(6333, 6356), weekdays_narrow: Span(6356, 6369),
    am: Span(6369, 6371), pm: Span(6371, 6373), layout: DateLayout::DayMonthYear, period_before_time: false,
};
static NB: LocaleNames = LocaleNames {
    months_wide: Span(6373, 6455), months_format: NONE_SPAN,
    months_abbr: Span(6455, 6513), months_narrow: Span(132, 155),
    weekdays_wide: Span(6513, 6565), weekdays_abbr: Span(6565, 6601),
    weekdays_short: Span(6601, 6630), weekdays_narrow: Span(6356, 6369),
    am: Span(1857, 1861), pm: Span(1861, 1865), layout: DateLayout::DotDay, period_before_time: false,
};
static DA: LocaleNames = LocaleNames {
    months_wide: Span(6630, 6713), months_format: NONE_SPAN,
    months_abbr: Span(6713, 6771), months_narrow: Span(132, 155),
    weekdays_wide: Span(6513, 6565), weekdays_abbr: Span(6565, 6601),
    weekdays_short: Span(6771, 6793), weekdays_narrow: Span(6356, 6369),
    am: Span(271, 273), pm: Span(273, 275), layout: DateLayout::DotDay, period_before_time: false,
};
static EL: LocaleNames = LocaleNames {
    months_wide: Span(6793, 7010), months_format: Span(7348, 7565),
    months_abbr: Span(7010, 7097), months_narrow: Span(7097, 7132),
    weekdays_wide: Span(7132, 7234), weekdays_abbr: Span(7234, 7282),
    weekdays_short: Span(7282, 7316), weekdays_narrow: Span(7316, 7336),
    am: Span(7336, 7342), pm: Span(7342, 7348), layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};
static TR: LocaleNames = LocaleNames {
    months_wide: Span(7565, 7645), months_format: NONE_SPAN,
    months_abbr: Span(7645, 7694), months_narrow: Span(7694, 7718),
    weekdays_wide: Span(7718, 7775), weekdays_abbr: Span(7775, 7803),
    weekdays_short: Span(7803, 7824), weekdays_narrow: Span(7824, 7838),
    am: Span(7838, 7842), pm: Span(7842, 7845), layout: DateLayout::DayMonthYear, period_before_time: true,
};
static AR: LocaleNames = LocaleNames {
    months_wide: Span(7845, 7982), months_format: NONE_SPAN,
    months_abbr: Span(7845, 7982), months_narrow: Span(7982, 8017),
    weekdays_wide: Span(8017, 8113), weekdays_abbr: Span(8017, 8113),
    weekdays_short: Span(8113, 8181), weekdays_narrow: Span(8181, 8201),
    am: Span(8201, 8203), pm: Span(8203, 8205), layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};
static HE: LocaleNames = LocaleNames {
    months_wide: Span(8205, 8336), months_format: NONE_SPAN,
    months_abbr: Span(8336, 8439), months_narrow: Span(3671, 3697),
    weekdays_wide: Span(8439, 8554), weekdays_abbr: Span(8554, 8632),
    weekdays_short: Span(8632, 8666), weekdays_narrow: Span(8632, 8666),
    am: Span(8666, 8678), pm: Span(8678, 8688), layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};
static HI: LocaleNames = LocaleNames {
    months_wide: Span(8688, 8882), months_format: NONE_SPAN,
    months_abbr: Span(8882, 9037), months_narrow: Span(9037, 9102),
    weekdays_wide: Span(9102, 9246), weekdays_abbr: Span(9246, 9327),
    weekdays_short: Span(9327, 9369), weekdays_narrow: Span(9327, 9369),
    am: Span(9369, 9371), pm: Span(9371, 9373), layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};
static TH: LocaleNames = LocaleNames {
    months_wide: Span(9373, 9642), months_format: NONE_SPAN,
    months_abbr: Span(9642, 9758), months_narrow: Span(9642, 9758),
    weekdays_wide: Span(9758, 9947), weekdays_abbr: Span(9947, 9987),
    weekdays_short: Span(9947, 9987), weekdays_narrow: Span(9987, 10020),
    am: Span(10020, 10050), pm: Span(10050, 10080), layout: DateLayout::DayMonthYear, period_before_time: false,
};
static VI: LocaleNames = LocaleNames {
    months_wide: Span(10080, 10190), months_format: NONE_SPAN,
    months_abbr: Span(10190, 10264), months_narrow: Span(3671, 3697),
    weekdays_wide: Span(10264, 10339), weekdays_abbr: Span(10339, 10371),
    weekdays_short: Span(10371, 10391), weekdays_narrow: Span(10371, 10391),
    am: Span(10391, 10393), pm: Span(10393, 10395), layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};
static ID: LocaleNames = LocaleNames {
    months_wide: Span(10395, 10481), months_format: NONE_SPAN,
    months_abbr: Span(10481, 10528), months_narrow: Span(132, 155),
    weekdays_wide: Span(10528, 10570), weekdays_abbr: Span(10570, 10597),
    weekdays_short: Span(10570, 10597), weekdays_narrow: Span(10597, 10610),
    am: Span(271, 273), pm: Span(273, 275), layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};
static MS: LocaleNames = LocaleNames {
    months_wide: Span(10610, 10691), months_format: NONE_SPAN,
    months_abbr: Span(10691, 10738), months_narrow: Span(10738, 10761),
    weekdays_wide: Span(10761, 10803), weekdays_abbr: Span(10803, 10830),
    weekdays_short: Span(10830, 10850), weekdays_narrow: Span(10850, 10863),
    am: Span(10863, 10865), pm: Span(10865, 10868), layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};
static JA: LocaleNames = LocaleNames {
    months_wide: Span(10868, 10930), months_format: NONE_SPAN,
    months_abbr: Span(10868, 10930), months_narrow: Span(3671, 3697),
    weekdays_wide: Span(10930, 10999), weekdays_abbr: Span(10999, 11026),
    weekdays_short: Span(10999, 11026), weekdays_narrow: Span(10999, 11026),
    am: Span(11026, 11032), pm: Span(11032, 11038), layout: DateLayout::JaCjk, period_before_time: true,
};
static KO: LocaleNames = LocaleNames {
    months_wide: Span(11038, 11100), months_format: NONE_SPAN,
    months_abbr: Span(11038, 11100), months_narrow: Span(11038, 11100),
    weekdays_wide: Span(11100, 11169), weekdays_abbr: Span(11169, 11196),
    weekdays_short: Span(11169, 11196), weekdays_narrow: Span(11169, 11196),
    am: Span(11196, 11202), pm: Span(11202, 11208), layout: DateLayout::KoCjk, period_before_time: true,
};
static ZH: LocaleNames = LocaleNames {
    months_wide: Span(11208, 11297), months_format: NONE_SPAN,
    months_abbr: Span(10868, 10930), months_narrow: Span(3671, 3697),
    weekdays_wide: Span(11297, 11366), weekdays_abbr: Span(11366, 11414),
    weekdays_short: Span(11414, 11441), weekdays_narrow: Span(11414, 11441),
    am: Span(11441, 11447), pm: Span(11447, 11453), layout: DateLayout::ZhCjk, period_before_time: true,
};
static ZH_HANT: LocaleNames = LocaleNames {
    months_wide: Span(10868, 10930), months_format: NONE_SPAN,
    months_abbr: Span(10868, 10930), months_narrow: Span(3671, 3697),
    weekdays_wide: Span(11297, 11366), weekdays_abbr: Span(11453, 11501),
    weekdays_short: Span(11414, 11441), weekdays_narrow: Span(11414, 11441),
    am: Span(11441, 11447), pm: Span(11447, 11453), layout: DateLayout::ZhCjk, period_before_time: true,
};
static CA: LocaleNames = LocaleNames {
    months_wide: Span(11501, 11583), months_format: Span(11785, 11906),
    months_abbr: Span(11583, 11643), months_narrow: Span(11643, 11679),
    weekdays_wide: Span(11679, 11738), weekdays_abbr: Span(11738, 11765),
    weekdays_short: Span(11738, 11765), weekdays_narrow: Span(11765, 11785),
    am: Span(1082, 1087), pm: Span(1087, 1092), layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};
static BG: LocaleNames = LocaleNames {
    months_wide: Span(11906, 12057), months_format: NONE_SPAN,
    months_abbr: Span(12057, 12142), months_narrow: Span(12142, 12177),
    weekdays_wide: Span(12177, 12279), weekdays_abbr: Span(3301, 3335),
    weekdays_short: Span(3301, 3335), weekdays_narrow: Span(12279, 12299),
    am: Span(12299, 12309), pm: Span(12309, 12319), layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};
static LT: LocaleNames = LocaleNames {
    months_wide: Span(12319, 12419), months_format: Span(12675, 12781),
    months_abbr: Span(12419, 12489), months_narrow: Span(12489, 12512),
    weekdays_wide: Span(12512, 12603), weekdays_abbr: Span(12603, 12624),
    weekdays_short: Span(12624, 12645), weekdays_narrow: Span(12645, 12659),
    am: Span(12659, 12669), pm: Span(12669, 12675), layout: DateLayout::LtYear, period_before_time: false,
};

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [(&str, &LocaleNames); 36] = [
        ("en", &EN),
        ("de", &DE),
        ("fr", &FR),
        ("es", &ES),
        ("it", &IT),
        ("pt", &PT),
        ("nl", &NL),
        ("pl", &PL),
        ("ru", &RU),
        ("uk", &UK),
        ("cs", &CS),
        ("sk", &SK),
        ("hr", &HR),
        ("sr", &SR),
        ("ro", &RO),
        ("hu", &HU),
        ("fi", &FI),
        ("sv", &SV),
        ("nb", &NB),
        ("da", &DA),
        ("el", &EL),
        ("tr", &TR),
        ("ar", &AR),
        ("he", &HE),
        ("hi", &HI),
        ("th", &TH),
        ("vi", &VI),
        ("id", &ID),
        ("ms", &MS),
        ("ja", &JA),
        ("ko", &KO),
        ("zh", &ZH),
        ("zh-Hant", &ZH_HANT),
        ("ca", &CA),
        ("bg", &BG),
        ("lt", &LT),
    ];

    fn fnv_bytes(mut h: u64, bytes: &[u8]) -> u64 {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    fn fnv_str(h: u64, s: &str) -> u64 {
        let h = fnv_bytes(h, &(s.len() as u32).to_le_bytes());
        fnv_bytes(h, s.as_bytes())
    }

    #[test]
    fn all_locales_decode_valid_utf8_and_match_digest() {
        assert_eq!(NAMES_POOL.len(), 12781);
        assert!(NAMES_POOL.len() < usize::from(u16::MAX));
        assert!(core::mem::size_of::<LocaleNames>() <= 48);

        let expected_format = ["pl", "ru", "uk", "cs", "sk", "hr", "fi", "el", "ca", "lt"];
        let mut format_count = 0usize;
        let mut digest = 0xcbf2_9ce4_8422_2325u64;

        for &(tag, loc) in &ALL {
            let (found, _) = lookup(tag);
            assert!(core::ptr::eq(found, loc), "lookup mismatch for {tag}");

            for span in [
                loc.months_wide,
                loc.months_abbr,
                loc.months_narrow,
                loc.weekdays_wide,
                loc.weekdays_abbr,
                loc.weekdays_short,
                loc.weekdays_narrow,
                loc.am,
                loc.pm,
            ] {
                assert!(span.0 <= span.1, "inverted span for {tag}");
                assert!(usize::from(span.1) <= NAMES_POOL.len(), "oob span for {tag}");
            }

            for months in [loc.months_wide(), loc.months_abbr(), loc.month_slice(NameWidth::Narrow)] {
                assert_eq!(months.split('|').count(), 12, "months count for {tag}");
                assert!(months.split('|').all(|s| !s.is_empty()), "empty month for {tag}");
            }
            assert_eq!(loc.month_slice(NameWidth::Wide), loc.months_wide());
            assert_eq!(loc.month_slice(NameWidth::Abbreviated), loc.months_abbr());
            assert_eq!(loc.month_slice(NameWidth::Short), loc.months_abbr());

            for wds in [
                loc.weekdays_wide(),
                loc.weekdays_abbr(),
                loc.weekdays_short(),
                loc.weekday_slice(NameWidth::Narrow),
            ] {
                assert_eq!(wds.split('|').count(), 7, "weekdays count for {tag}");
                assert!(wds.split('|').all(|s| !s.is_empty()), "empty weekday for {tag}");
            }
            assert_eq!(loc.weekday_slice(NameWidth::Wide), loc.weekdays_wide());
            assert_eq!(loc.weekday_slice(NameWidth::Abbreviated), loc.weekdays_abbr());
            assert_eq!(loc.weekday_slice(NameWidth::Short), loc.weekdays_short());

            assert!(!loc.am().is_empty() && !loc.pm().is_empty(), "empty am/pm for {tag}");

            let w12 = split_12(loc.months_wide());
            for (i, &expected) in w12.iter().enumerate() {
                assert_eq!(pipe_nth(loc.months_wide(), i), expected);
            }
            let wd7 = split_7(loc.weekdays_wide());
            for (i, &expected) in wd7.iter().enumerate() {
                assert_eq!(pipe_nth(loc.weekdays_wide(), i), expected);
            }

            digest = fnv_str(digest, loc.months_wide());
            match loc.months_format() {
                Some(fmt) => {
                    assert!(expected_format.contains(&tag), "unexpected months_format for {tag}");
                    assert_eq!(fmt.split('|').count(), 12, "format months count for {tag}");
                    assert!(fmt.split('|').all(|s| !s.is_empty()), "empty format month for {tag}");
                    format_count += 1;
                    digest = fnv_bytes(digest, &[1]);
                    digest = fnv_str(digest, fmt);
                }
                None => {
                    assert_eq!(loc.months_format, NONE_SPAN);
                    digest = fnv_bytes(digest, &[0]);
                }
            }
            for field in [
                loc.months_abbr(),
                loc.month_slice(NameWidth::Narrow),
                loc.weekdays_wide(),
                loc.weekdays_abbr(),
                loc.weekdays_short(),
                loc.weekday_slice(NameWidth::Narrow),
                loc.am(),
                loc.pm(),
            ] {
                digest = fnv_str(digest, field);
            }
            digest = fnv_bytes(digest, &[loc.layout as u8, u8::from(loc.period_before_time)]);
        }

        assert_eq!(format_count, expected_format.len());
        assert_eq!(digest, 0xdb818fddddabde89);
    }

    #[test]
    fn none_span_distinct_from_empty_some_and_spot_checks() {
        let empty_some = LocaleNames {
            months_format: Span(0, 0),
            ..EN
        };
        assert_eq!(empty_some.months_format(), Some(""));
        assert_eq!(EN.months_format(), None);

        assert_eq!(AR.am(), "ص");
        assert_eq!(AR.pm(), "م");
        assert_eq!(pipe_nth(LT.months_format().unwrap(), 2), "kovo");
        assert_eq!(pipe_nth(ZH.weekdays_wide(), 0), "星期日");
        assert_eq!(pipe_nth(ZH_HANT.weekdays_wide(), 0), "星期日");
        assert_eq!(KO.am(), "오전");
        assert_eq!(KO.pm(), "오후");
        assert_eq!(KO.period_before_time, true);

        assert!(core::ptr::eq(lookup("zh-TW").0, &ZH_HANT));
        assert!(core::ptr::eq(lookup("zh_HK").0, &ZH_HANT));
        assert!(core::ptr::eq(lookup("zh-MO").0, &ZH_HANT));
        assert!(core::ptr::eq(lookup("zh-CN").0, &ZH));
        assert!(core::ptr::eq(lookup("nn").0, &NB));
        assert!(core::ptr::eq(lookup("no").0, &NB));
        assert!(core::ptr::eq(lookup("iw").0, &HE));
        assert!(core::ptr::eq(lookup("in").0, &ID));
        assert_eq!(lookup("en-GB").1, DateLayout::EnGb);
        assert_eq!(lookup("en-001").1, DateLayout::EnGb);
        assert_eq!(lookup("en-US").1, DateLayout::EnUs);
        assert!(core::ptr::eq(lookup("aaaaaaaaa-GB").0, &EN));
        assert_eq!(lookup("aaaaaaaaa-GB").1, DateLayout::EnUs);
        assert!(core::ptr::eq(lookup("café").0, &EN));
    }

    #[test]
    fn normalize_parts_and_pipe_nth_edge_cases() {
        let n = normalize_parts("  ZH_Hant_HK.UTF-8@collation=phonebook ");
        assert_eq!((n.lang(), n.script(), n.region()), ("zh", Some("hant"), Some("hk")));

        let n = normalize_parts("");
        assert_eq!((n.lang(), n.script(), n.region()), ("en", None, None));

        let n = normalize_parts("   .UTF-8@euro");
        assert_eq!((n.lang(), n.script(), n.region()), ("en", None, None));

        let n = normalize_parts("en_longscript_GB");
        assert_eq!((n.lang(), n.script(), n.region()), ("en", None, Some("gb")));

        let n = normalize_parts("es-419");
        assert_eq!((n.lang(), n.script(), n.region()), ("es", None, Some("419")));

        let n = normalize_parts("en-GB-Latn");
        assert_eq!((n.lang(), n.script(), n.region()), ("en", None, Some("gb")));

        let n = normalize_parts("en-u-gb");
        assert_eq!((n.lang(), n.script(), n.region()), ("en", None, None));

        let n = normalize_parts("abcdefgh");
        assert_eq!(n.lang(), "abcdefgh");
        let n = normalize_parts("abcdefghi");
        assert_eq!(n.lang(), "");

        let n = normalize_parts("café");
        assert_eq!(n.lang(), "");
        let n = normalize_parts("en-éé-GB");
        assert_eq!((n.lang(), n.script(), n.region()), ("en", None, Some("gb")));

        assert_eq!(pipe_nth("a|b|c", 0), "a");
        assert_eq!(pipe_nth("a|b|c", 2), "c");
        assert_eq!(pipe_nth("a|b|c", 3), "");
        assert_eq!(pipe_nth("a|b|c", usize::MAX), "");
        assert_eq!(pipe_nth("a||c", 1), "");
        assert_eq!(pipe_nth("a||c", 2), "c");
        assert_eq!(pipe_nth("", 0), "");
        assert_eq!(pipe_nth("", 4), "");
    }
}
