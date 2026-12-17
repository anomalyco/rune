//! Compact CLDR `relativeTime` tables for native and non-browser targets (`0 B` on browser
//! `wasm32-unknown-unknown`, which delegates to `Intl.RelativeTimeFormat`).

#![forbid(unsafe_code)]

use super::datetime::RelativeUnit;
use super::names_data::normalize_parts;
use crate::format::PluralCategory;

/// Compact `|`-delimited relative time strings for one language.
///
/// - `future` / `past`: template with `{0}` (formatted number) and `{u}` (unit noun).
/// - `units`: 8 entries in `RelativeUnit` order (`Second..Year`). Each entry is either an
///   invariant noun (`"日"`), `"one|other"` (`"day|days"`), or `"one|few|many|other"` for Slavic
///   and multi-form plural languages.
/// - `now`: named `Auto` term for `0 Second`.
/// - `days`: `|`-separated 5-slot `[-2, -1, 0, +1, +2]` named `Auto` day terms (empty slot falls
///   back to numeric).
/// - `weeks` / `months` / `quarters` / `years`: `|`-separated 3-slot `[-1, 0, +1]` named `Auto`
///   terms (empty slot falls back to numeric).
pub(super) struct RelativeLocale {
    pub(super) future: &'static str,
    pub(super) past: &'static str,
    pub(super) units: [&'static str; 8],
    pub(super) now: &'static str,
    pub(super) days: &'static str,
    pub(super) weeks: &'static str,
    pub(super) months: &'static str,
    pub(super) quarters: &'static str,
    pub(super) years: &'static str,
}

impl RelativeLocale {
    pub(super) fn auto_term(&self, value: i64, unit: RelativeUnit) -> Option<&'static str> {
        let candidate = match unit {
            RelativeUnit::Second => (value == 0).then_some(self.now),
            RelativeUnit::Minute | RelativeUnit::Hour => None,
            RelativeUnit::Day => match value {
                -2 => nth(self.days, 0),
                -1 => nth(self.days, 1),
                0 => nth(self.days, 2),
                1 => nth(self.days, 3),
                2 => nth(self.days, 4),
                _ => None,
            },
            RelativeUnit::Week => tri(self.weeks, value),
            RelativeUnit::Month => tri(self.months, value),
            RelativeUnit::Quarter => tri(self.quarters, value),
            RelativeUnit::Year => tri(self.years, value),
        };
        candidate.filter(|s| !s.is_empty())
    }

    pub(super) fn unit_noun(&self, unit: RelativeUnit, cat: PluralCategory) -> &'static str {
        let packed = self.units[unit.index()];
        let parts: Vec<&str> = packed.split('|').collect();
        match parts.as_slice() {
            [only] => only,
            [one, other] => match cat {
                PluralCategory::One => one,
                _ => other,
            },
            [one, few, many, other] => match cat {
                PluralCategory::One => one,
                PluralCategory::Few => few,
                PluralCategory::Many => many,
                _ => other,
            },
            _ => packed,
        }
    }
}

fn nth(packed: &'static str, index: usize) -> Option<&'static str> {
    packed.split('|').nth(index)
}

fn tri(packed: &'static str, value: i64) -> Option<&'static str> {
    match value {
        -1 => nth(packed, 0),
        0 => nth(packed, 1),
        1 => nth(packed, 2),
        _ => None,
    }
}

pub(super) fn lookup(tag: &str) -> &'static RelativeLocale {
    let (lang, script, region) = normalize_parts(tag);
    if lang == "zh" {
        let hant = matches!(script.as_deref(), Some("hant"))
            || matches!(region.as_deref(), Some("tw" | "hk" | "mo"));
        return if hant { &ZH_HANT } else { &ZH };
    }
    match lang.as_str() {
        "en" => &EN,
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
    }
}

static EN: RelativeLocale = RelativeLocale {
    future: "in {0} {u}", past: "{0} {u} ago",
    units: ["second|seconds", "minute|minutes", "hour|hours", "day|days", "week|weeks", "month|months", "quarter|quarters", "year|years"],
    now: "now", days: "|yesterday|today|tomorrow|",
    weeks: "last week|this week|next week", months: "last month|this month|next month",
    quarters: "last quarter|this quarter|next quarter", years: "last year|this year|next year",
};

static DE: RelativeLocale = RelativeLocale {
    future: "in {0} {u}", past: "vor {0} {u}",
    units: ["Sekunde|Sekunden", "Minute|Minuten", "Stunde|Stunden", "Tag|Tagen", "Woche|Wochen", "Monat|Monaten", "Quartal|Quartalen", "Jahr|Jahren"],
    now: "jetzt", days: "vorgestern|gestern|heute|morgen|übermorgen",
    weeks: "letzte Woche|diese Woche|nächste Woche", months: "letzten Monat|diesen Monat|nächsten Monat",
    quarters: "letztes Quartal|dieses Quartal|nächstes Quartal", years: "letztes Jahr|dieses Jahr|nächstes Jahr",
};

static FR: RelativeLocale = RelativeLocale {
    future: "dans {0} {u}", past: "il y a {0} {u}",
    units: ["seconde|secondes", "minute|minutes", "heure|heures", "jour|jours", "semaine|semaines", "mois|mois", "trimestre|trimestres", "an|ans"],
    now: "maintenant", days: "avant-hier|hier|aujourd’hui|demain|après-demain",
    weeks: "la semaine dernière|cette semaine|la semaine prochaine", months: "le mois dernier|ce mois-ci|le mois prochain",
    quarters: "le trimestre dernier|ce trimestre|le trimestre prochain", years: "l’année dernière|cette année|l’année prochaine",
};

static ES: RelativeLocale = RelativeLocale {
    future: "dentro de {0} {u}", past: "hace {0} {u}",
    units: ["segundo|segundos", "minuto|minutos", "hora|horas", "día|días", "semana|semanas", "mes|meses", "trimestre|trimestres", "año|años"],
    now: "ahora", days: "anteayer|ayer|hoy|mañana|pasado mañana",
    weeks: "la semana pasada|esta semana|la próxima semana", months: "el mes pasado|este mes|el próximo mes",
    quarters: "el trimestre pasado|este trimestre|el próximo trimestre", years: "el año pasado|este año|el próximo año",
};

static IT: RelativeLocale = RelativeLocale {
    future: "tra {0} {u}", past: "{0} {u} fa",
    units: ["secondo|secondi", "minuto|minuti", "ora|ore", "giorno|giorni", "settimana|settimane", "mese|mesi", "trimestre|trimestri", "anno|anni"],
    now: "ora", days: "l’altro ieri|ieri|oggi|domani|dopodomani",
    weeks: "settimana scorsa|questa settimana|settimana prossima", months: "mese scorso|questo mese|mese prossimo",
    quarters: "trimestre scorso|questo trimestre|trimestre prossimo", years: "anno scorso|quest’anno|anno prossimo",
};

static PT: RelativeLocale = RelativeLocale {
    future: "em {0} {u}", past: "há {0} {u}",
    units: ["segundo|segundos", "minuto|minutos", "hora|horas", "dia|dias", "semana|semanas", "mês|meses", "trimestre|trimestres", "ano|anos"],
    now: "agora", days: "anteontem|ontem|hoje|amanhã|depois de amanhã",
    weeks: "semana passada|esta semana|próxima semana", months: "mês passado|este mês|próximo mês",
    quarters: "último trimestre|este trimestre|próximo trimestre", years: "ano passado|este ano|próximo ano",
};

static NL: RelativeLocale = RelativeLocale {
    future: "over {0} {u}", past: "{0} {u} geleden",
    units: ["seconde|seconden", "minuut|minuten", "uur|uur", "dag|dagen", "week|weken", "maand|maanden", "kwartaal|kwartalen", "jaar|jaar"],
    now: "nu", days: "eergisteren|gisteren|vandaag|morgen|overmorgen",
    weeks: "vorige week|deze week|volgende week", months: "vorige maand|deze maand|volgende maand",
    quarters: "vorig kwartaal|dit kwartaal|volgend kwartaal", years: "vorig jaar|dit jaar|volgend jaar",
};

static PL: RelativeLocale = RelativeLocale {
    future: "za {0} {u}", past: "{0} {u} temu",
    units: [
        "sekundę|sekundy|sekund|sekundy", "minutę|minuty|minut|minuty",
        "godzinę|godziny|godzin|godziny", "dzień|dni|dni|dnia",
        "tydzień|tygodnie|tygodni|tygodnia", "miesiąc|miesiące|miesięcy|miesiąca",
        "kwartał|kwartały|kwartałów|kwartału", "rok|lata|lat|roku",
    ],
    now: "teraz", days: "przedwczoraj|wczoraj|dzisiaj|jutro|pojutrze",
    weeks: "w zeszłym tygodniu|w tym tygodniu|w przyszłym tygodniu",
    months: "w zeszłym miesiącu|w tym miesiącu|w przyszłym miesiącu",
    quarters: "w zeszłym kwartale|w tym kwartale|w przyszłym kwartale",
    years: "w zeszłym roku|w tym roku|w przyszłym roku",
};

static RU: RelativeLocale = RelativeLocale {
    future: "через {0} {u}", past: "{0} {u} назад",
    units: [
        "секунду|секунды|секунд|секунды", "минуту|минуты|минут|минуты",
        "час|часа|часов|часа", "день|дня|дней|дня",
        "неделю|недели|недель|недели", "месяц|месяца|месяцев|месяца",
        "квартал|квартала|кварталов|квартала", "год|года|лет|года",
    ],
    now: "сейчас", days: "позавчера|вчера|сегодня|завтра|послезавтра",
    weeks: "на прошлой неделе|на этой неделе|на следующей неделе",
    months: "в прошлом месяце|в этом месяце|в следующем месяце",
    quarters: "в прошлом квартале|в этом квартале|в следующем квартале",
    years: "в прошлом году|в этом году|в следующем году",
};

static UK: RelativeLocale = RelativeLocale {
    future: "через {0} {u}", past: "{0} {u} тому",
    units: [
        "секунду|секунди|секунд|секунди", "хвилину|хвилини|хвилин|хвилини",
        "годину|години|годин|години", "день|дні|днів|дня",
        "тиждень|тижні|тижнів|тижня", "місяць|місяці|місяців|місяця",
        "квартал|квартали|кварталів|кварталу", "рік|роки|років|року",
    ],
    now: "зараз", days: "позавчора|учора|сьогодні|завтра|післязавтра",
    weeks: "минулого тижня|цього тижня|наступного тижня",
    months: "минулого місяця|цього місяця|наступного місяця",
    quarters: "минулого кварталу|цього кварталу|наступного кварталу",
    years: "торік|цього року|наступного року",
};

static CS: RelativeLocale = RelativeLocale {
    future: "za {0} {u}", past: "před {0} {u}",
    units: ["sekundu|sekundy|sekund|sekundy", "minutu|minuty|minut|minuty", "hodinu|hodiny|hodin|hodiny", "den|dny|dní|dne", "týden|týdny|týdnů|týdne", "měsíc|měsíce|měsíců|měsíce", "čtvrtletí", "rok|roky|let|roku"],
    now: "nyní", days: "předevčírem|včera|dnes|zítra|pozítří",
    weeks: "minulý týden|tento týden|příští týden", months: "minulý měsíc|tento měsíc|příští měsíc",
    quarters: "minulé čtvrtletí|toto čtvrtletí|příští čtvrtletí", years: "minulý rok|tento rok|příští rok",
};

static SK: RelativeLocale = RelativeLocale {
    future: "o {0} {u}", past: "pred {0} {u}",
    units: ["sekundu|sekundy|sekúnd|sekundy", "minútu|minúty|minút|minúty", "hodinu|hodiny|hodín|hodiny", "deň|dni|dní|dňa", "týždeň|týždne|týždňov|týždňa", "mesiac|mesiace|mesiacov|mesiaca", "štvrťrok|štvrťroky|štvrťrokov|štvrťroka", "rok|roky|rokov|roka"],
    now: "teraz", days: "predvčerom|včera|dnes|zajtra|pozajtra",
    weeks: "minulý týždeň|tento týždeň|budúci týždeň", months: "minulý mesiac|tento mesiac|budúci mesiac",
    quarters: "minulý štvrťrok|tento štvrťrok|budúci štvrťrok", years: "minulý rok|tento rok|budúci rok",
};

static HR: RelativeLocale = RelativeLocale {
    future: "za {0} {u}", past: "prije {0} {u}",
    units: ["sekundu|sekunde|sekundi|sekunde", "minutu|minute|minuta|minute", "sat|sata|sati|sata", "dan|dana|dana|dana", "tjedan|tjedna|tjedana|tjedna", "mjesec|mjeseca|mjeseci|mjeseca", "kvartal|kvartala|kvartala|kvartala", "godinu|godine|godina|godine"],
    now: "sad", days: "prekjučer|jučer|danas|sutra|prekosutra",
    weeks: "prošli tjedan|ovaj tjedan|sljedeći tjedan", months: "prošli mjesec|ovaj mjesec|sljedeći mjesec",
    quarters: "prošli kvartal|ovaj kvartal|sljedeći kvartal", years: "prošle godine|ove godine|sljedeće godine",
};

static SR: RelativeLocale = RelativeLocale {
    future: "за {0} {u}", past: "пре {0} {u}",
    units: ["секунду|секунде|секунди|секунде", "минут|минута|минута|минута", "сат|сата|сати|сата", "дан|дана|дана|дана", "недељу|недеље|недеља|недеље", "месец|месеца|месеци|месеца", "квартал|квартала|квартала|квартала", "годину|године|година|године"],
    now: "сада", days: "прекјуче|јуче|данас|сутра|прекосутра",
    weeks: "прошле недеље|ове недеље|следеће недеље", months: "прошлог месеца|овог месеца|следећег месеца",
    quarters: "прошлог квартала|овог квартала|следећег квартала", years: "прошле године|ове године|следеће године",
};

static RO: RelativeLocale = RelativeLocale {
    future: "peste {0} {u}", past: "acum {0} {u}",
    units: ["secundă|secunde", "minut|minute", "oră|ore", "zi|zile", "săptămână|săptămâni", "lună|luni", "trimestru|trimestre", "an|ani"],
    now: "acum", days: "alaltăieri|ieri|azi|mâine|poimâine",
    weeks: "săptămâna trecută|săptămâna aceasta|săptămâna viitoare", months: "luna trecută|luna aceasta|luna viitoare",
    quarters: "trimestrul trecut|trimestrul acesta|trimestrul viitor", years: "anul trecut|anul acesta|anul viitor",
};

static HU: RelativeLocale = RelativeLocale {
    future: "{0} {u} múlva", past: "{0} {u} ezelőtt",
    units: ["másodperc", "perc", "óra", "nap", "hét", "hónap", "negyedév", "év"],
    now: "most", days: "tegnapelőtt|tegnap|ma|holnap|holnapután",
    weeks: "előző hét|ez a hét|következő hét", months: "előző hónap|ez a hónap|következő hónap",
    quarters: "előző negyedév|ez a negyedév|következő negyedév", years: "előző év|ez az év|következő év",
};

static FI: RelativeLocale = RelativeLocale {
    future: "{0} {u} päästä", past: "{0} {u} sitten",
    units: ["sekunnin|sekunnin", "minuutin|minuutin", "tunnin|tunnin", "päivän|päivän", "viikon|viikon", "kuukauden|kuukauden", "neljännesvuoden|neljännesvuoden", "vuoden|vuoden"],
    now: "nyt", days: "toissa päivänä|eilen|tänään|huomenna|ylihuomenna",
    weeks: "viime viikolla|tällä viikolla|ensi viikolla", months: "viime kuussa|tässä kuussa|ensi kuussa",
    quarters: "viime neljännesvuonna|tänä neljännesvuonna|ensi neljännesvuonna", years: "viime vuonna|tänä vuonna|ensi vuonna",
};

static SV: RelativeLocale = RelativeLocale {
    future: "om {0} {u}", past: "för {0} {u} sedan",
    units: ["sekund|sekunder", "minut|minuter", "timme|timmar", "dag|dagar", "vecka|veckor", "månad|månader", "kvartal|kvartal", "år|år"],
    now: "nu", days: "i förrgår|i går|i dag|i morgon|i övermorgon",
    weeks: "förra veckan|denna vecka|nästa vecka", months: "förra månaden|denna månad|nästa månad",
    quarters: "förra kvartalet|detta kvartal|nästa kvartal", years: "i fjol|i år|nästa år",
};

static NB: RelativeLocale = RelativeLocale {
    future: "om {0} {u}", past: "for {0} {u} siden",
    units: ["sekund|sekunder", "minutt|minutter", "time|timer", "dag|dager", "uke|uker", "måned|måneder", "kvartal|kvartaler", "år|år"],
    now: "nå", days: "i forgårs|i går|i dag|i morgen|i overmorgen",
    weeks: "forrige uke|denne uken|neste uke", months: "forrige måned|denne måneden|neste måned",
    quarters: "forrige kvartal|dette kvartalet|neste kvartal", years: "i fjor|i år|neste år",
};

static DA: RelativeLocale = RelativeLocale {
    future: "om {0} {u}", past: "for {0} {u} siden",
    units: ["sekund|sekunder", "minut|minutter", "time|timer", "dag|dage", "uge|uger", "måned|måneder", "kvartal|kvartaler", "år|år"],
    now: "nu", days: "i forgårs|i går|i dag|i morgen|i overmorgen",
    weeks: "sidste uge|denne uge|næste uge", months: "sidste måned|denne måned|næste måned",
    quarters: "sidste kvartal|dette kvartal|næste kvartal", years: "sidste år|i år|næste år",
};

static EL: RelativeLocale = RelativeLocale {
    future: "σε {0} {u}", past: "πριν από {0} {u}",
    units: ["δευτερόλεπτο|δευτερόλεπτα", "λεπτό|λεπτά", "ώρα|ώρες", "ημέρα|ημέρες", "εβδομάδα|εβδομάδες", "μήνα|μήνες", "τρίμηνο|τρίμηνα", "έτος|έτη"],
    now: "τώρα", days: "προχθές|χθες|σήμερα|αύριο|μεθαύριο",
    weeks: "προηγούμενη εβδομάδα|αυτήν την εβδομάδα|επόμενη εβδομάδα",
    months: "προηγούμενος μήνας|αυτός ο μήνας|επόμενος μήνας",
    quarters: "προηγούμενο τρίμηνο|τρέχον τρίμηνο|επόμενο τρίμηνο",
    years: "πέρυσι|φέτος|του χρόνου",
};

static TR: RelativeLocale = RelativeLocale {
    future: "{0} {u} sonra", past: "{0} {u} önce",
    units: ["saniye", "dakika", "saat", "gün", "hafta", "ay", "çeyrek", "yıl"],
    now: "şimdi", days: "evvelsi gün|dün|bugün|yarın|öbür gün",
    weeks: "geçen hafta|bu hafta|gelecek hafta", months: "geçen ay|bu ay|gelecek ay",
    quarters: "geçen çeyrek|bu çeyrek|gelecek çeyrek", years: "geçen yıl|bu yıl|gelecek yıl",
};

static AR: RelativeLocale = RelativeLocale {
    future: "خلال {0} {u}", past: "قبل {0} {u}",
    units: ["ثانية|ثوانٍ", "دقيقة|دقائق", "ساعة|ساعات", "يوم|أيام", "أسبوع|أسابيع", "شهر|أشهر", "ربع سنة|أرباع سنة", "سنة|سنوات"],
    now: "الآن", days: "أول أمس|أمس|اليوم|غدًا|بعد الغد",
    weeks: "الأسبوع الماضي|هذا الأسبوع|الأسبوع القادم", months: "الشهر الماضي|هذا الشهر|الشهر القادم",
    quarters: "الربع الأخير|هذا الربع|الربع القادم", years: "السنة الماضية|هذه السنة|السنة القادمة",
};

static HE: RelativeLocale = RelativeLocale {
    future: "בעוד {0} {u}", past: "לפני {0} {u}",
    units: ["שנייה|שניות", "דקה|דקות", "שעה|שעות", "יום|ימים", "שבוע|שבועות", "חודש|חודשים", "רבעון|רבעונים", "שנה|שנים"],
    now: "עכשיו", days: "שלשום|אתמול|היום|מחר|מחרתיים",
    weeks: "השבוע שעבר|השבוע|השבוע הבא", months: "החודש שעבר|החודש|החודש הבא",
    quarters: "הרבעון הקודם|רבעון זה|הרבעון הבא", years: "השנה שעברה|השנה|השנה הבאה",
};

static HI: RelativeLocale = RelativeLocale {
    future: "{0} {u} में", past: "{0} {u} पहले",
    units: ["सेकंड", "मिनट", "घंटे", "दिन", "सप्ताह", "महीने", "तिमाही", "वर्ष"],
    now: "अब", days: "बीता परसों|कल|आज|कल|परसों",
    weeks: "पिछला सप्ताह|यह सप्ताह|अगला सप्ताह", months: "पिछला माह|यह माह|अगला माह",
    quarters: "पिछली तिमाही|यह तिमाही|अगली तिमाही", years: "पिछला वर्ष|यह वर्ष|अगला वर्ष",
};

static TH: RelativeLocale = RelativeLocale {
    future: "ในอีก {0} {u}", past: "{0} {u}ที่ผ่านมา",
    units: ["วินาที", "นาที", "ชั่วโมง", "วัน", "สัปดาห์", "เดือน", "ไตรมาส", "ปี"],
    now: "ขณะนี้", days: "เมื่อวานซืน|เมื่อวาน|วันนี้|พรุ่งนี้|มะรืนนี้",
    weeks: "สัปดาห์ที่แล้ว|สัปดาห์นี้|สัปดาห์หน้า", months: "เดือนที่แล้ว|เดือนนี้|เดือนหน้า",
    quarters: "ไตรมาสที่แล้ว|ไตรมาสนี้|ไตรมาสหน้า", years: "ปีที่แล้ว|ปีนี้|ปีหน้า",
};

static VI: RelativeLocale = RelativeLocale {
    future: "sau {0} {u} nữa", past: "{0} {u} trước",
    units: ["giây", "phút", "giờ", "ngày", "tuần", "tháng", "quý", "năm"],
    now: "bây giờ", days: "Hôm kia|Hôm qua|Hôm nay|Ngày mai|Ngày kia",
    weeks: "tuần trước|tuần này|tuần sau", months: "tháng trước|tháng này|tháng sau",
    quarters: "quý trước|quý này|quý sau", years: "năm ngoái|năm nay|năm sau",
};

static ID: RelativeLocale = RelativeLocale {
    future: "dalam {0} {u}", past: "{0} {u} yang lalu",
    units: ["detik", "menit", "jam", "hari", "minggu", "bulan", "kuartal", "tahun"],
    now: "sekarang", days: "kemarin lusa|kemarin|hari ini|besok|lusa",
    weeks: "minggu lalu|minggu ini|minggu depan", months: "bulan lalu|bulan ini|bulan berikutnya",
    quarters: "kuartal lalu|kuartal ini|kuartal berikutnya", years: "tahun lalu|tahun ini|tahun depan",
};

static MS: RelativeLocale = RelativeLocale {
    future: "dalam {0} {u}", past: "{0} {u} lalu",
    units: ["saat", "minit", "jam", "hari", "minggu", "bulan", "suku tahun", "tahun"],
    now: "sekarang", days: "kelmarin|semalam|hari ini|esok|lusa",
    weeks: "minggu lalu|minggu ini|minggu depan", months: "bulan lalu|bulan ini|bulan depan",
    quarters: "suku tahun lalu|suku tahun ini|suku tahun depan", years: "tahun lalu|tahun ini|tahun depan",
};

static JA: RelativeLocale = RelativeLocale {
    future: "{0} {u}後", past: "{0} {u}前",
    units: ["秒", "分", "時間", "日", "週間", "か月", "四半期", "年"],
    now: "今", days: "一昨日|昨日|今日|明日|明後日",
    weeks: "先週|今週|来週", months: "先月|今月|来月",
    quarters: "前四半期|今四半期|翌四半期", years: "昨年|今年|来年",
};

static KO: RelativeLocale = RelativeLocale {
    future: "{0}{u} 후", past: "{0}{u} 전",
    units: ["초", "분", "시간", "일", "주", "개월", "분기", "년"],
    now: "지금", days: "그저께|어제|오늘|내일|모레",
    weeks: "지난주|이번 주|다음 주", months: "지난달|이번 달|다음 달",
    quarters: "지난 분기|이번 분기|다음 분기", years: "작년|올해|내년",
};

static ZH: RelativeLocale = RelativeLocale {
    future: "{0}{u}后", past: "{0}{u}前",
    units: ["秒钟", "分钟", "小时", "天", "周", "个月", "个季度", "年"],
    now: "现在", days: "前天|昨天|今天|明天|后天",
    weeks: "上周|本周|下周", months: "上个月|本月|下个月",
    quarters: "上季度|本季度|下季度", years: "去年|今年|明年",
};

static ZH_HANT: RelativeLocale = RelativeLocale {
    future: "{0} {u}後", past: "{0} {u}前",
    units: ["秒", "分鐘", "小時", "天", "週", "個月", "季", "年"],
    now: "現在", days: "前天|昨天|今天|明天|後天",
    weeks: "上週|本週|下週", months: "上個月|這個月|下個月",
    quarters: "上一季|這一季|下一季", years: "去年|今年|明年",
};

static CA: RelativeLocale = RelativeLocale {
    future: "d’aquí a {0} {u}", past: "fa {0} {u}",
    units: ["segon|segons", "minut|minuts", "hora|hores", "dia|dies", "setmana|setmanes", "mes|mesos", "trimestre|trimestres", "any|anys"],
    now: "ara", days: "abans-d’ahir|ahir|avui|demà|demà passat",
    weeks: "la setmana passada|aquesta setmana|la setmana que ve", months: "el mes passat|aquest mes|el mes que ve",
    quarters: "el trimestre passat|aquest trimestre|el trimestre que ve", years: "l’any passat|enguany|l’any que ve",
};

static BG: RelativeLocale = RelativeLocale {
    future: "след {0} {u}", past: "преди {0} {u}",
    units: ["секунда|секунди", "минута|минути", "час|часа", "ден|дни", "седмица|седмици", "месец|месеца", "тримесечие|тримесечия", "година|години"],
    now: "сега", days: "завчера|вчера|днес|утре|вдругиден",
    weeks: "миналата седмица|тази седмица|следващата седмица", months: "миналия месец|този месец|следващия месец",
    quarters: "миналото тримесечие|това тримесечие|следващото тримесечие", years: "миналата година|тази година|следващата година",
};

static LT: RelativeLocale = RelativeLocale {
    future: "po {0} {u}", past: "prieš {0} {u}",
    units: ["sekundės|sekundžių|sekundžių|sekundės", "minutės|minučių|minučių|minutės", "valandos|valandų|valandų|valandos", "dienos|dienų|dienų|dienos", "savaitės|savaičių|savaičių|savaitės", "mėnesio|mėnesių|mėnesių|mėnesio", "ketvirčio|ketvirčių|ketvirčių|ketvirčio", "metų|metų|metų|metų"],
    now: "dabar", days: "užvakar|vakar|šiandien|rytoj|poryt",
    weeks: "praėjusią savaitę|šią savaitę|kitą savaitę", months: "praėjusį mėnesį|šį mėnesį|kitą mėnesį",
    quarters: "praėjusį ketvirtį|šį ketvirtį|kitą ketvirtį", years: "praėjusiais metais|šiais metais|kitais metais",
};