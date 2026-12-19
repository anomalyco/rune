//! Compact CLDR month, weekday, day-period, and date-layout tables for native and non-browser
//! targets (`0 B` on browser `wasm32-unknown-unknown`, which delegates to `Intl.DateTimeFormat`).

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

/// Compact `|`-delimited CLDR calendar names for one language.
pub(super) struct LocaleNames {
    pub(super) months_wide: &'static str,
    pub(super) months_format: Option<&'static str>,
    pub(super) months_abbr: &'static str,
    pub(super) months_narrow: &'static str,
    pub(super) weekdays_wide: &'static str,
    pub(super) weekdays_abbr: &'static str,
    pub(super) weekdays_short: &'static str,
    pub(super) weekdays_narrow: &'static str,
    pub(super) am: &'static str,
    pub(super) pm: &'static str,
    pub(super) layout: DateLayout,
    pub(super) period_before_time: bool,
}

impl LocaleNames {
    pub(super) fn month_slice(&self, width: NameWidth) -> &'static str {
        match width {
            NameWidth::Wide => self.months_wide,
            NameWidth::Abbreviated | NameWidth::Short => self.months_abbr,
            NameWidth::Narrow => self.months_narrow,
        }
    }

    pub(super) fn weekday_slice(&self, width: NameWidth) -> &'static str {
        match width {
            NameWidth::Wide => self.weekdays_wide,
            NameWidth::Abbreviated => self.weekdays_abbr,
            NameWidth::Short => self.weekdays_short,
            NameWidth::Narrow => self.weekdays_narrow,
        }
    }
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

pub(super) fn lookup(tag: &str) -> (&'static LocaleNames, DateLayout) {
    let norm = normalize_parts(tag);
    let lang = norm.0.as_str();
    let script = norm.1.as_deref();
    let region = norm.2.as_deref();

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
                    "gb" | "au" | "nz" | "ie" | "in" | "sg" | "za" | "hk" | "ke" | "ng" | "001"
                        | "150"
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

pub(super) fn normalize_parts(tag: &str) -> (String, Option<String>, Option<String>) {
    let head = tag.trim().split(['.', '@']).next().unwrap_or("");
    let mut parts = head.split(['-', '_']).filter(|s| !s.is_empty());
    let lang = parts.next().unwrap_or("en").to_ascii_lowercase();
    let mut script = None;
    let mut region = None;
    for part in parts {
        if part.len() == 1 {
            break;
        }
        if script.is_none()
            && region.is_none()
            && part.len() == 4
            && part.bytes().all(|b| b.is_ascii_alphabetic())
        {
            script = Some(part.to_ascii_lowercase());
        } else if region.is_none()
            && ((part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()))
                || (part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit())))
        {
            region = Some(part.to_ascii_lowercase());
        }
    }
    (lang, script, region)
}

static EN: LocaleNames = LocaleNames {
    months_wide: "January|February|March|April|May|June|July|August|September|October|November|December",
    months_format: None,
    months_abbr: "Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec",
    months_narrow: "J|F|M|A|M|J|J|A|S|O|N|D",
    weekdays_wide: "Sunday|Monday|Tuesday|Wednesday|Thursday|Friday|Saturday",
    weekdays_abbr: "Sun|Mon|Tue|Wed|Thu|Fri|Sat",
    weekdays_short: "Su|Mo|Tu|We|Th|Fr|Sa",
    weekdays_narrow: "S|M|T|W|T|F|S",
    am: "AM", pm: "PM", layout: DateLayout::EnUs, period_before_time: false,
};

static DE: LocaleNames = LocaleNames {
    months_wide: "Januar|Februar|März|April|Mai|Juni|Juli|August|September|Oktober|November|Dezember",
    months_format: None,
    months_abbr: "Jan.|Feb.|März|Apr.|Mai|Juni|Juli|Aug.|Sept.|Okt.|Nov.|Dez.",
    months_narrow: "J|F|M|A|M|J|J|A|S|O|N|D",
    weekdays_wide: "Sonntag|Montag|Dienstag|Mittwoch|Donnerstag|Freitag|Samstag",
    weekdays_abbr: "So.|Mo.|Di.|Mi.|Do.|Fr.|Sa.",
    weekdays_short: "So|Mo|Di|Mi|Do|Fr|Sa",
    weekdays_narrow: "S|M|D|M|D|F|S",
    am: "AM", pm: "PM", layout: DateLayout::DotDay, period_before_time: false,
};

static FR: LocaleNames = LocaleNames {
    months_wide: "janvier|février|mars|avril|mai|juin|juillet|août|septembre|octobre|novembre|décembre",
    months_format: None,
    months_abbr: "janv.|févr.|mars|avr.|mai|juin|juil.|août|sept.|oct.|nov.|déc.",
    months_narrow: "J|F|M|A|M|J|J|A|S|O|N|D",
    weekdays_wide: "dimanche|lundi|mardi|mercredi|jeudi|vendredi|samedi",
    weekdays_abbr: "dim.|lun.|mar.|mer.|jeu.|ven.|sam.",
    weekdays_short: "di|lu|ma|me|je|ve|sa",
    weekdays_narrow: "D|L|M|M|J|V|S",
    am: "AM", pm: "PM", layout: DateLayout::DayMonthYear, period_before_time: false,
};

static ES: LocaleNames = LocaleNames {
    months_wide: "enero|febrero|marzo|abril|mayo|junio|julio|agosto|septiembre|octubre|noviembre|diciembre",
    months_format: None,
    months_abbr: "ene|feb|mar|abr|may|jun|jul|ago|sept|oct|nov|dic",
    months_narrow: "E|F|M|A|M|J|J|A|S|O|N|D",
    weekdays_wide: "domingo|lunes|martes|miércoles|jueves|viernes|sábado",
    weekdays_abbr: "dom|lun|mar|mié|jue|vie|sáb",
    weekdays_short: "DO|LU|MA|MI|JU|VI|SA",
    weekdays_narrow: "D|L|M|X|J|V|S",
    am: "a. m.", pm: "p. m.", layout: DateLayout::DeConnector, period_before_time: false,
};

static IT: LocaleNames = LocaleNames {
    months_wide: "gennaio|febbraio|marzo|aprile|maggio|giugno|luglio|agosto|settembre|ottobre|novembre|dicembre",
    months_format: None,
    months_abbr: "gen|feb|mar|apr|mag|giu|lug|ago|set|ott|nov|dic",
    months_narrow: "G|F|M|A|M|G|L|A|S|O|N|D",
    weekdays_wide: "domenica|lunedì|martedì|mercoledì|giovedì|venerdì|sabato",
    weekdays_abbr: "dom|lun|mar|mer|gio|ven|sab",
    weekdays_short: "dom|lun|mar|mer|gio|ven|sab",
    weekdays_narrow: "D|L|M|M|G|V|S",
    am: "AM", pm: "PM", layout: DateLayout::DayMonthYear, period_before_time: false,
};

static PT: LocaleNames = LocaleNames {
    months_wide: "janeiro|fevereiro|março|abril|maio|junho|julho|agosto|setembro|outubro|novembro|dezembro",
    months_format: None,
    months_abbr: "jan.|fev.|mar.|abr.|mai.|jun.|jul.|ago.|set.|out.|nov.|dez.",
    months_narrow: "J|F|M|A|M|J|J|A|S|O|N|D",
    weekdays_wide: "domingo|segunda-feira|terça-feira|quarta-feira|quinta-feira|sexta-feira|sábado",
    weekdays_abbr: "dom.|seg.|ter.|qua.|qui.|sex.|sáb.",
    weekdays_short: "dom.|seg.|ter.|qua.|qui.|sex.|sáb.",
    weekdays_narrow: "D|S|T|Q|Q|S|S",
    am: "AM", pm: "PM", layout: DateLayout::DeConnector, period_before_time: false,
};

static NL: LocaleNames = LocaleNames {
    months_wide: "januari|februari|maart|april|mei|juni|juli|augustus|september|oktober|november|december",
    months_format: None,
    months_abbr: "jan|feb|mrt|apr|mei|jun|jul|aug|sep|okt|nov|dec",
    months_narrow: "J|F|M|A|M|J|J|A|S|O|N|D",
    weekdays_wide: "zondag|maandag|dinsdag|woensdag|donderdag|vrijdag|zaterdag",
    weekdays_abbr: "zo|ma|di|wo|do|vr|za",
    weekdays_short: "zo|ma|di|wo|do|vr|za",
    weekdays_narrow: "Z|M|D|W|D|V|Z",
    am: "a.m.", pm: "p.m.", layout: DateLayout::DayMonthYear, period_before_time: false,
};

static PL: LocaleNames = LocaleNames {
    months_wide: "styczeń|luty|marzec|kwiecień|maj|czerwiec|lipiec|sierpień|wrzesień|październik|listopad|grudzień",
    months_format: Some("stycznia|lutego|marca|kwietnia|maja|czerwca|lipca|sierpnia|września|października|listopada|grudnia"),
    months_abbr: "sty|lut|mar|kwi|maj|cze|lip|sie|wrz|paź|lis|gru",
    months_narrow: "S|L|M|K|M|C|L|S|W|P|L|G",
    weekdays_wide: "niedziela|poniedziałek|wtorek|środa|czwartek|piątek|sobota",
    weekdays_abbr: "niedz.|pon.|wt.|śr.|czw.|pt.|sob.",
    weekdays_short: "ndz|pon|wt|śr|czw|pt|sob",
    weekdays_narrow: "N|P|W|Ś|C|P|S",
    am: "AM", pm: "PM", layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};

static RU: LocaleNames = LocaleNames {
    months_wide: "январь|февраль|март|апрель|май|июнь|июль|август|сентябрь|октябрь|ноябрь|декабрь",
    months_format: Some("января|февраля|марта|апреля|мая|июня|июля|августа|сентября|октября|ноября|декабря"),
    months_abbr: "янв.|февр.|мар.|апр.|май|июн.|июл.|авг.|сент.|окт.|нояб.|дек.",
    months_narrow: "Я|Ф|М|А|М|И|И|А|С|О|Н|Д",
    weekdays_wide: "воскресенье|понедельник|вторник|среда|четверг|пятница|суббота",
    weekdays_abbr: "вс|пн|вт|ср|чт|пт|сб",
    weekdays_short: "вс|пн|вт|ср|чт|пт|сб",
    weekdays_narrow: "В|П|В|С|Ч|П|С",
    am: "AM", pm: "PM", layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};

static UK: LocaleNames = LocaleNames {
    months_wide: "січень|лютий|березень|квітень|травень|червень|липень|серпень|вересень|жовтень|листопад|грудень",
    months_format: Some("січня|лютого|березня|квітня|травня|червня|липня|серпня|вересня|жовтня|листопада|грудня"),
    months_abbr: "січ.|лют.|бер.|квіт.|трав.|черв.|лип.|серп.|вер.|жовт.|лист.|груд.",
    months_narrow: "С|Л|Б|К|Т|Ч|Л|С|В|Ж|Л|Г",
    weekdays_wide: "неділя|понеділок|вівторок|середа|четвер|п’ятниця|субота",
    weekdays_abbr: "нд|пн|вт|ср|чт|пт|сб",
    weekdays_short: "нд|пн|вт|ср|чт|пт|сб",
    weekdays_narrow: "Н|П|В|С|Ч|П|С",
    am: "дп", pm: "пп", layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};

static CS: LocaleNames = LocaleNames {
    months_wide: "leden|únor|březen|duben|květen|červen|červenec|srpen|září|říjen|listopad|prosinec",
    months_format: Some("ledna|února|března|dubna|května|června|července|srpna|září|října|listopadu|prosince"),
    months_abbr: "led|úno|bře|dub|kvě|čvn|čvc|srp|zář|říj|lis|pro",
    months_narrow: "1|2|3|4|5|6|7|8|9|10|11|12",
    weekdays_wide: "neděle|pondělí|úterý|středa|čtvrtek|pátek|sobota",
    weekdays_abbr: "ne|po|út|st|čt|pá|so",
    weekdays_short: "ne|po|út|st|čt|pá|so",
    weekdays_narrow: "N|P|Ú|S|Č|P|S",
    am: "dop.", pm: "odp.", layout: DateLayout::DotDay, period_before_time: false,
};

static SK: LocaleNames = LocaleNames {
    months_wide: "január|február|marec|apríl|máj|jún|júl|august|september|október|november|december",
    months_format: Some("januára|februára|marca|apríla|mája|júna|júla|augusta|septembra|októbra|novembra|decembra"),
    months_abbr: "jan|feb|mar|apr|máj|jún|júl|aug|sep|okt|nov|dec",
    months_narrow: "j|f|m|a|m|j|j|a|s|o|n|d",
    weekdays_wide: "nedeľa|pondelok|utorok|streda|štvrtok|piatok|sobota",
    weekdays_abbr: "ne|po|ut|st|št|pi|so",
    weekdays_short: "ne|po|ut|st|št|pi|so",
    weekdays_narrow: "n|p|u|s|š|p|s",
    am: "AM", pm: "PM", layout: DateLayout::DotDay, period_before_time: false,
};

static HR: LocaleNames = LocaleNames {
    months_wide: "siječanj|veljača|ožujak|travanj|svibanj|lipanj|srpanj|kolovoz|rujan|listopad|studeni|prosinac",
    months_format: Some("siječnja|veljače|ožujka|travnja|svibnja|lipnja|srpnja|kolovoza|rujna|listopada|studenoga|prosinca"),
    months_abbr: "sij|velj|ožu|tra|svi|lip|srp|kol|ruj|lis|stu|pro",
    months_narrow: "1.|2.|3.|4.|5.|6.|7.|8.|9.|10.|11.|12.",
    weekdays_wide: "nedjelja|ponedjeljak|utorak|srijeda|četvrtak|petak|subota",
    weekdays_abbr: "ned|pon|uto|sri|čet|pet|sub",
    weekdays_short: "ned|pon|uto|sri|čet|pet|sub",
    weekdays_narrow: "N|P|U|S|Č|P|S",
    am: "AM", pm: "PM", layout: DateLayout::DotDay, period_before_time: false,
};

static SR: LocaleNames = LocaleNames {
    months_wide: "јануар|фебруар|март|април|мај|јун|јул|август|септембар|октобар|новембар|децембар",
    months_format: None,
    months_abbr: "јан|феб|мар|апр|мај|јун|јул|авг|сеп|окт|нов|дец",
    months_narrow: "ј|ф|м|а|м|ј|ј|а|с|о|н|д",
    weekdays_wide: "недеља|понедељак|уторак|среда|четвртак|петак|субота",
    weekdays_abbr: "нед|пон|уто|сре|чет|пет|суб",
    weekdays_short: "не|по|ут|ср|че|пе|су",
    weekdays_narrow: "н|п|у|с|ч|п|с",
    am: "AM", pm: "PM", layout: DateLayout::DotDay, period_before_time: false,
};

static RO: LocaleNames = LocaleNames {
    months_wide: "ianuarie|februarie|martie|aprilie|mai|iunie|iulie|august|septembrie|octombrie|noiembrie|decembrie",
    months_format: None,
    months_abbr: "ian.|feb.|mar.|apr.|mai|iun.|iul.|aug.|sept.|oct.|nov.|dec.",
    months_narrow: "I|F|M|A|M|I|I|A|S|O|N|D",
    weekdays_wide: "duminică|luni|marți|miercuri|joi|vineri|sâmbătă",
    weekdays_abbr: "dum.|lun.|mar.|mie.|joi|vin.|sâm.",
    weekdays_short: "du.|lu.|ma.|mi.|joi|vi.|sâ.",
    weekdays_narrow: "D|L|M|M|J|V|S",
    am: "a.m.", pm: "p.m.", layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};

static HU: LocaleNames = LocaleNames {
    months_wide: "január|február|március|április|május|június|július|augusztus|szeptember|október|november|december",
    months_format: None,
    months_abbr: "jan.|febr.|márc.|ápr.|máj.|jún.|júl.|aug.|szept.|okt.|nov.|dec.",
    months_narrow: "J|F|M|Á|M|J|J|A|Sz|O|N|D",
    weekdays_wide: "vasárnap|hétfő|kedd|szerda|csütörtök|péntek|szombat",
    weekdays_abbr: "V|H|K|Sze|Cs|P|Szo",
    weekdays_short: "V|H|K|Sze|Cs|P|Szo",
    weekdays_narrow: "V|H|K|Sz|Cs|P|Sz",
    am: "de.", pm: "du.", layout: DateLayout::HuDot, period_before_time: true,
};

static FI: LocaleNames = LocaleNames {
    months_wide: "tammikuu|helmikuu|maaliskuu|huhtikuu|toukokuu|kesäkuu|heinäkuu|elokuu|syyskuu|lokakuu|marraskuu|joulukuu",
    months_format: Some("tammikuuta|helmikuuta|maaliskuuta|huhtikuuta|toukokuuta|kesäkuuta|heinäkuuta|elokuuta|syyskuuta|lokakuuta|marraskuuta|joulukuuta"),
    months_abbr: "tammi|helmi|maalis|huhti|touko|kesä|heinä|elo|syys|loka|marras|joulu",
    months_narrow: "T|H|M|H|T|K|H|E|S|L|M|J",
    weekdays_wide: "sunnuntai|maanantai|tiistai|keskiviikko|torstai|perjantai|lauantai",
    weekdays_abbr: "su|ma|ti|ke|to|pe|la",
    weekdays_short: "su|ma|ti|ke|to|pe|la",
    weekdays_narrow: "S|M|T|K|T|P|L",
    am: "ap.", pm: "ip.", layout: DateLayout::DotDay, period_before_time: false,
};

static SV: LocaleNames = LocaleNames {
    months_wide: "januari|februari|mars|april|maj|juni|juli|augusti|september|oktober|november|december",
    months_format: None,
    months_abbr: "jan.|feb.|mars|apr.|maj|juni|juli|aug.|sep.|okt.|nov.|dec.",
    months_narrow: "J|F|M|A|M|J|J|A|S|O|N|D",
    weekdays_wide: "söndag|måndag|tisdag|onsdag|torsdag|fredag|lördag",
    weekdays_abbr: "sön|mån|tis|ons|tors|fre|lör",
    weekdays_short: "sö|må|ti|on|to|fr|lö",
    weekdays_narrow: "S|M|T|O|T|F|L",
    am: "fm", pm: "em", layout: DateLayout::DayMonthYear, period_before_time: false,
};

static NB: LocaleNames = LocaleNames {
    months_wide: "januar|februar|mars|april|mai|juni|juli|august|september|oktober|november|desember",
    months_format: None,
    months_abbr: "jan.|feb.|mar.|apr.|mai|jun.|jul.|aug.|sep.|okt.|nov.|des.",
    months_narrow: "J|F|M|A|M|J|J|A|S|O|N|D",
    weekdays_wide: "søndag|mandag|tirsdag|onsdag|torsdag|fredag|lørdag",
    weekdays_abbr: "søn.|man.|tir.|ons.|tor.|fre.|lør.",
    weekdays_short: "sø.|ma.|ti.|on.|to.|fr.|lø.",
    weekdays_narrow: "S|M|T|O|T|F|L",
    am: "a.m.", pm: "p.m.", layout: DateLayout::DotDay, period_before_time: false,
};

static DA: LocaleNames = LocaleNames {
    months_wide: "januar|februar|marts|april|maj|juni|juli|august|september|oktober|november|december",
    months_format: None,
    months_abbr: "jan.|feb.|mar.|apr.|maj|jun.|jul.|aug.|sep.|okt.|nov.|dec.",
    months_narrow: "J|F|M|A|M|J|J|A|S|O|N|D",
    weekdays_wide: "søndag|mandag|tirsdag|onsdag|torsdag|fredag|lørdag",
    weekdays_abbr: "søn.|man.|tir.|ons.|tor.|fre.|lør.",
    weekdays_short: "sø|ma|ti|on|to|fr|lø",
    weekdays_narrow: "S|M|T|O|T|F|L",
    am: "AM", pm: "PM", layout: DateLayout::DotDay, period_before_time: false,
};

static EL: LocaleNames = LocaleNames {
    months_wide: "Ιανουάριος|Φεβρουάριος|Μάρτιος|Απρίλιος|Μάιος|Ιούνιος|Ιούλιος|Αύγουστος|Σεπτέμβριος|Οκτώβριος|Νοέμβριος|Δεκέμβριος",
    months_format: Some("Ιανουαρίου|Φεβρουαρίου|Μαρτίου|Απριλίου|Μαΐου|Ιουνίου|Ιουλίου|Αυγούστου|Σεπτεμβρίου|Οκτωβρίου|Νοεμβρίου|Δεκεμβρίου"),
    months_abbr: "Ιαν|Φεβ|Μάρ|Απρ|Μάι|Ιούν|Ιούλ|Αύγ|Σεπ|Οκτ|Νοέ|Δεκ",
    months_narrow: "Ι|Φ|Μ|Α|Μ|Ι|Ι|Α|Σ|Ο|Ν|Δ",
    weekdays_wide: "Κυριακή|Δευτέρα|Τρίτη|Τετάρτη|Πέμπτη|Παρασκευή|Σάββατο",
    weekdays_abbr: "Κυρ|Δευ|Τρί|Τετ|Πέμ|Παρ|Σάβ",
    weekdays_short: "Κυ|Δε|Τρ|Τε|Πέ|Πα|Σά",
    weekdays_narrow: "Κ|Δ|Τ|Τ|Π|Π|Σ",
    am: "π.μ.", pm: "μ.μ.", layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};

static TR: LocaleNames = LocaleNames {
    months_wide: "Ocak|Şubat|Mart|Nisan|Mayıs|Haziran|Temmuz|Ağustos|Eylül|Ekim|Kasım|Aralık",
    months_format: None,
    months_abbr: "Oca|Şub|Mar|Nis|May|Haz|Tem|Ağu|Eyl|Eki|Kas|Ara",
    months_narrow: "O|Ş|M|N|M|H|T|A|E|E|K|A",
    weekdays_wide: "Pazar|Pazartesi|Salı|Çarşamba|Perşembe|Cuma|Cumartesi",
    weekdays_abbr: "Paz|Pzt|Sal|Çar|Per|Cum|Cmt",
    weekdays_short: "Pa|Pt|Sa|Ça|Pe|Cu|Ct",
    weekdays_narrow: "P|P|S|Ç|P|C|C",
    am: "ÖÖ", pm: "ÖS", layout: DateLayout::DayMonthYear, period_before_time: true,
};

static AR: LocaleNames = LocaleNames {
    months_wide: "يناير|فبراير|مارس|أبريل|مايو|يونيو|يوليو|أغسطس|سبتمبر|أكتوبر|نوفمبر|ديسمبر",
    months_format: None,
    months_abbr: "يناير|فبراير|مارس|أبريل|مايو|يونيو|يوليو|أغسطس|سبتمبر|أكتوبر|نوفمبر|ديسمبر",
    months_narrow: "ي|ف|م|أ|و|ن|ل|غ|س|ك|ب|د",
    weekdays_wide: "الأحد|الاثنين|الثلاثاء|الأربعاء|الخميس|الجمعة|السبت",
    weekdays_abbr: "الأحد|الاثنين|الثلاثاء|الأربعاء|الخميس|الجمعة|السبت",
    weekdays_short: "أحد|اثنين|ثلاثاء|أربعاء|خميس|جمعة|سبت",
    weekdays_narrow: "ح|ن|ث|ر|خ|ج|س",
    am: "ص", pm: "م", layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};

static HE: LocaleNames = LocaleNames {
    months_wide: "ינואר|פברואר|מרץ|אפריל|מאי|יוני|יולי|אוגוסט|ספטמבר|אוקטובר|נובמבר|דצמבר",
    months_format: None,
    months_abbr: "ינו׳|פבר׳|מרץ|אפר׳|מאי|יוני|יולי|אוג׳|ספט׳|אוק׳|נוב׳|דצמ׳",
    months_narrow: "1|2|3|4|5|6|7|8|9|10|11|12",
    weekdays_wide: "יום ראשון|יום שני|יום שלישי|יום רביעי|יום חמישי|יום שישי|יום שבת",
    weekdays_abbr: "יום א׳|יום ב׳|יום ג׳|יום ד׳|יום ה׳|יום ו׳|שבת",
    weekdays_short: "א׳|ב׳|ג׳|ד׳|ה׳|ו׳|ש׳",
    weekdays_narrow: "א׳|ב׳|ג׳|ד׳|ה׳|ו׳|ש׳",
    am: "לפנה״צ", pm: "אחה״צ", layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};

static HI: LocaleNames = LocaleNames {
    months_wide: "जनवरी|फ़रवरी|मार्च|अप्रैल|मई|जून|जुलाई|अगस्त|सितंबर|अक्तूबर|नवंबर|दिसंबर",
    months_format: None,
    months_abbr: "जन॰|फ़र॰|मार्च|अप्रैल|मई|जून|जुल॰|अग॰|सित॰|अक्तू॰|नवं॰|दिस॰",
    months_narrow: "ज|फ़|मा|अ|म|जू|जु|अ|सि|अ|न|दि",
    weekdays_wide: "रविवार|सोमवार|मंगलवार|बुधवार|गुरुवार|शुक्रवार|शनिवार",
    weekdays_abbr: "रवि|सोम|मंगल|बुध|गुरु|शुक्र|शनि",
    weekdays_short: "र|सो|मं|बु|गु|शु|श",
    weekdays_narrow: "र|सो|मं|बु|गु|शु|श",
    am: "am", pm: "pm", layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};

static TH: LocaleNames = LocaleNames {
    months_wide: "มกราคม|กุมภาพันธ์|มีนาคม|เมษายน|พฤษภาคม|มิถุนายน|กรกฎาคม|สิงหาคม|กันยายน|ตุลาคม|พฤศจิกายน|ธันวาคม",
    months_format: None,
    months_abbr: "ม.ค.|ก.พ.|มี.ค.|เม.ย.|พ.ค.|มิ.ย.|ก.ค.|ส.ค.|ก.ย.|ต.ค.|พ.ย.|ธ.ค.",
    months_narrow: "ม.ค.|ก.พ.|มี.ค.|เม.ย.|พ.ค.|มิ.ย.|ก.ค.|ส.ค.|ก.ย.|ต.ค.|พ.ย.|ธ.ค.",
    weekdays_wide: "วันอาทิตย์|วันจันทร์|วันอังคาร|วันพุธ|วันพฤหัสบดี|วันศุกร์|วันเสาร์",
    weekdays_abbr: "อา.|จ.|อ.|พ.|พฤ.|ศ.|ส.",
    weekdays_short: "อา.|จ.|อ.|พ.|พฤ.|ศ.|ส.",
    weekdays_narrow: "อา|จ|อ|พ|พฤ|ศ|ส",
    am: "ก่อนเที่ยง", pm: "หลังเที่ยง", layout: DateLayout::DayMonthYear, period_before_time: false,
};

static VI: LocaleNames = LocaleNames {
    months_wide: "Tháng 1|Tháng 2|Tháng 3|Tháng 4|Tháng 5|Tháng 6|Tháng 7|Tháng 8|Tháng 9|Tháng 10|Tháng 11|Tháng 12",
    months_format: None,
    months_abbr: "Thg 1|Thg 2|Thg 3|Thg 4|Thg 5|Thg 6|Thg 7|Thg 8|Thg 9|Thg 10|Thg 11|Thg 12",
    months_narrow: "1|2|3|4|5|6|7|8|9|10|11|12",
    weekdays_wide: "Chủ Nhật|Thứ Hai|Thứ Ba|Thứ Tư|Thứ Năm|Thứ Sáu|Thứ Bảy",
    weekdays_abbr: "CN|Th 2|Th 3|Th 4|Th 5|Th 6|Th 7",
    weekdays_short: "CN|T2|T3|T4|T5|T6|T7",
    weekdays_narrow: "CN|T2|T3|T4|T5|T6|T7",
    am: "SA", pm: "CH", layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};

static ID: LocaleNames = LocaleNames {
    months_wide: "Januari|Februari|Maret|April|Mei|Juni|Juli|Agustus|September|Oktober|November|Desember",
    months_format: None,
    months_abbr: "Jan|Feb|Mar|Apr|Mei|Jun|Jul|Agu|Sep|Okt|Nov|Des",
    months_narrow: "J|F|M|A|M|J|J|A|S|O|N|D",
    weekdays_wide: "Minggu|Senin|Selasa|Rabu|Kamis|Jumat|Sabtu",
    weekdays_abbr: "Min|Sen|Sel|Rab|Kam|Jum|Sab",
    weekdays_short: "Min|Sen|Sel|Rab|Kam|Jum|Sab",
    weekdays_narrow: "M|S|S|R|K|J|S",
    am: "AM", pm: "PM", layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};

static MS: LocaleNames = LocaleNames {
    months_wide: "Januari|Februari|Mac|April|Mei|Jun|Julai|Ogos|September|Oktober|November|Disember",
    months_format: None,
    months_abbr: "Jan|Feb|Mac|Apr|Mei|Jun|Jul|Ogo|Sep|Okt|Nov|Dis",
    months_narrow: "J|F|M|A|M|J|J|O|S|O|N|D",
    weekdays_wide: "Ahad|Isnin|Selasa|Rabu|Khamis|Jumaat|Sabtu",
    weekdays_abbr: "Ahd|Isn|Sel|Rab|Kha|Jum|Sab",
    weekdays_short: "Ah|Is|Se|Ra|Kh|Ju|Sa",
    weekdays_narrow: "A|I|S|R|K|J|S",
    am: "PG", pm: "PTG", layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};

static JA: LocaleNames = LocaleNames {
    months_wide: "1月|2月|3月|4月|5月|6月|7月|8月|9月|10月|11月|12月",
    months_format: None,
    months_abbr: "1月|2月|3月|4月|5月|6月|7月|8月|9月|10月|11月|12月",
    months_narrow: "1|2|3|4|5|6|7|8|9|10|11|12",
    weekdays_wide: "日曜日|月曜日|火曜日|水曜日|木曜日|金曜日|土曜日",
    weekdays_abbr: "日|月|火|水|木|金|土",
    weekdays_short: "日|月|火|水|木|金|土",
    weekdays_narrow: "日|月|火|水|木|金|土",
    am: "午前", pm: "午後", layout: DateLayout::JaCjk, period_before_time: true,
};

static KO: LocaleNames = LocaleNames {
    months_wide: "1월|2월|3월|4월|5월|6월|7월|8월|9월|10월|11월|12월",
    months_format: None,
    months_abbr: "1월|2월|3월|4월|5월|6월|7월|8월|9월|10월|11월|12월",
    months_narrow: "1월|2월|3월|4월|5월|6월|7월|8월|9월|10월|11월|12월",
    weekdays_wide: "일요일|월요일|화요일|수요일|목요일|금요일|토요일",
    weekdays_abbr: "일|월|화|수|목|금|토",
    weekdays_short: "일|월|화|수|목|금|토",
    weekdays_narrow: "일|월|화|수|목|금|토",
    am: "오전", pm: "오후", layout: DateLayout::KoCjk, period_before_time: true,
};

static ZH: LocaleNames = LocaleNames {
    months_wide: "一月|二月|三月|四月|五月|六月|七月|八月|九月|十月|十一月|十二月",
    months_format: None,
    months_abbr: "1月|2月|3月|4月|5月|6月|7月|8月|9月|10月|11月|12月",
    months_narrow: "1|2|3|4|5|6|7|8|9|10|11|12",
    weekdays_wide: "星期日|星期一|星期二|星期三|星期四|星期五|星期六",
    weekdays_abbr: "周日|周一|周二|周三|周四|周五|周六",
    weekdays_short: "日|一|二|三|四|五|六",
    weekdays_narrow: "日|一|二|三|四|五|六",
    am: "上午", pm: "下午", layout: DateLayout::ZhCjk, period_before_time: true,
};

static ZH_HANT: LocaleNames = LocaleNames {
    months_wide: "1月|2月|3月|4月|5月|6月|7月|8月|9月|10月|11月|12月",
    months_format: None,
    months_abbr: "1月|2月|3月|4月|5月|6月|7月|8月|9月|10月|11月|12月",
    months_narrow: "1|2|3|4|5|6|7|8|9|10|11|12",
    weekdays_wide: "星期日|星期一|星期二|星期三|星期四|星期五|星期六",
    weekdays_abbr: "週日|週一|週二|週三|週四|週五|週六",
    weekdays_short: "日|一|二|三|四|五|六",
    weekdays_narrow: "日|一|二|三|四|五|六",
    am: "上午", pm: "下午", layout: DateLayout::ZhCjk, period_before_time: true,
};

static CA: LocaleNames = LocaleNames {
    months_wide: "gener|febrer|març|abril|maig|juny|juliol|agost|setembre|octubre|novembre|desembre",
    months_format: Some("de gener|de febrer|de març|d’abril|de maig|de juny|de juliol|d’agost|de setembre|d’octubre|de novembre|de desembre"),
    months_abbr: "gen.|febr.|març|abr.|maig|juny|jul.|ag.|set.|oct.|nov.|des.",
    months_narrow: "GN|FB|MÇ|AB|MG|JN|JL|AG|ST|OC|NV|DS",
    weekdays_wide: "diumenge|dilluns|dimarts|dimecres|dijous|divendres|dissabte",
    weekdays_abbr: "dg.|dl.|dt.|dc.|dj.|dv.|ds.",
    weekdays_short: "dg.|dl.|dt.|dc.|dj.|dv.|ds.",
    weekdays_narrow: "dg|dl|dt|dc|dj|dv|ds",
    am: "a. m.", pm: "p. m.", layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};

static BG: LocaleNames = LocaleNames {
    months_wide: "януари|февруари|март|април|май|юни|юли|август|септември|октомври|ноември|декември",
    months_format: None,
    months_abbr: "яну|фев|март|апр|май|юни|юли|авг|сеп|окт|ное|дек",
    months_narrow: "я|ф|м|а|м|ю|ю|а|с|о|н|д",
    weekdays_wide: "неделя|понеделник|вторник|сряда|четвъртък|петък|събота",
    weekdays_abbr: "нд|пн|вт|ср|чт|пт|сб",
    weekdays_short: "нд|пн|вт|ср|чт|пт|сб",
    weekdays_narrow: "н|п|в|с|ч|п|с",
    am: "пр.об.", pm: "сл.об.", layout: DateLayout::CommaWeekdayDmy, period_before_time: false,
};

static LT: LocaleNames = LocaleNames {
    months_wide: "sausis|vasaris|kovas|balandis|gegužė|birželis|liepa|rugpjūtis|rugsėjis|spalis|lapkritis|gruodis",
    months_format: Some("sausio|vasario|kovo|balandžio|gegužės|birželio|liepos|rugpjūčio|rugsėjo|spalio|lapkričio|gruodžio"),
    months_abbr: "saus.|vas.|kov.|bal.|geg.|birž.|liep.|rugp.|rugs.|spal.|lapkr.|gruod.",
    months_narrow: "S|V|K|B|G|B|L|R|R|S|L|G",
    weekdays_wide: "sekmadienis|pirmadienis|antradienis|trečiadienis|ketvirtadienis|penktadienis|šeštadienis",
    weekdays_abbr: "sk|pr|an|tr|kt|pn|št",
    weekdays_short: "Sk|Pr|An|Tr|Kt|Pn|Št",
    weekdays_narrow: "S|P|A|T|K|P|Š",
    am: "priešpiet", pm: "popiet", layout: DateLayout::LtYear, period_before_time: false,
};