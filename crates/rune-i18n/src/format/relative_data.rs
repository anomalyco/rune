//! Compact CLDR `relativeTime` tables for native and non-browser targets (`0 B` on browser
//! `wasm32-unknown-unknown`, which delegates to `Intl.RelativeTimeFormat`).
//!
//! All 36 locale entries store pointer-free `u16` byte spans into [`REL_POOL`] so the table lives
//! entirely in read-only `.rodata` with zero dynamic pointer relocations.

#![forbid(unsafe_code)]

use super::datetime::RelativeUnit;
use super::names_data::normalize_parts;
use crate::format::PluralCategory;

/// Inclusive-exclusive UTF-8 byte span into [`REL_POOL`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span(u16, u16);

#[inline]
fn pool_str(span: Span) -> &'static str {
    &REL_POOL[usize::from(span.0)..usize::from(span.1)]
}

/// Compact `|`-delimited relative time strings for one language, backed by [`REL_POOL`].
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RelativeLocale {
    future: Span,
    past: Span,
    units: [Span; 8],
    now: Span,
    days: Span,
    weeks: Span,
    months: Span,
    quarters: Span,
    years: Span,
}

impl RelativeLocale {
    #[inline]
    pub(super) fn future(&self) -> &'static str {
        pool_str(self.future)
    }

    #[inline]
    pub(super) fn past(&self) -> &'static str {
        pool_str(self.past)
    }

    pub(super) fn auto_term(&self, value: i64, unit: RelativeUnit) -> Option<&'static str> {
        let candidate = match unit {
            RelativeUnit::Second => {
                if value == 0 {
                    Some(pool_str(self.now))
                } else {
                    None
                }
            }
            RelativeUnit::Minute | RelativeUnit::Hour => None,
            RelativeUnit::Day => {
                let days = pool_str(self.days);
                match value {
                    -2 => nth(days, 0),
                    -1 => nth(days, 1),
                    0 => nth(days, 2),
                    1 => nth(days, 3),
                    2 => nth(days, 4),
                    _ => None,
                }
            }
            RelativeUnit::Week => tri(pool_str(self.weeks), value),
            RelativeUnit::Month => tri(pool_str(self.months), value),
            RelativeUnit::Quarter => tri(pool_str(self.quarters), value),
            RelativeUnit::Year => tri(pool_str(self.years), value),
        };
        candidate.filter(|s| !s.is_empty())
    }

    pub(super) fn unit_noun(&self, unit: RelativeUnit, cat: PluralCategory) -> &'static str {
        select_unit_noun(pool_str(self.units[unit.index()]), cat)
    }
}

fn select_unit_noun(packed: &str, cat: PluralCategory) -> &str {
    let mut it = packed.split('|');
    match (it.next(), it.next(), it.next(), it.next(), it.next()) {
        (Some(only), None, _, _, _) => only,
        (Some(one), Some(other), None, _, _) => match cat {
            PluralCategory::One => one,
            _ => other,
        },
        (Some(one), Some(few), Some(many), Some(other), None) => match cat {
            PluralCategory::One => one,
            PluralCategory::Few => few,
            PluralCategory::Many => many,
            _ => other,
        },
        _ => packed,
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
    let norm = normalize_parts(tag);
    if norm.lang() == "zh" {
        let hant = matches!(norm.script(), Some("hant"))
            || matches!(norm.region(), Some("tw" | "hk" | "mo"));
        return if hant { &ZH_HANT } else { &ZH };
    }
    match norm.lang() {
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

/// Deduplicated UTF-8 string pool for all 36 locales (14553 B, 533 unique strings).
const REL_POOL: &str = concat!(
    "in {0} {u}{0} {u} agonow|yesterday|today|tomorrow|last week|this week|next weeklast mont",
    "h|this month|next monthlast quarter|this quarter|next quarterlast year|this year|next ye",
    "arsecond|secondsminute|minuteshour|hoursday|daysweek|weeksmonth|monthsquarter|quartersye",
    "ar|yearsvor {0} {u}jetztvorgestern|gestern|heute|morgen|übermorgenletzte Woche|diese Wo",
    "che|nächste Wocheletzten Monat|diesen Monat|nächsten Monatletztes Quartal|dieses Quart",
    "al|nächstes Quartalletztes Jahr|dieses Jahr|nächstes JahrSekunde|SekundenMinute|Minute",
    "nStunde|StundenTag|TagenWoche|WochenMonat|MonatenQuartal|QuartalenJahr|Jahrendans {0} {u",
    "}il y a {0} {u}maintenantavant-hier|hier|aujourd’hui|demain|après-demainla semaine de",
    "rnière|cette semaine|la semaine prochainele mois dernier|ce mois-ci|le mois prochainle ",
    "trimestre dernier|ce trimestre|le trimestre prochainl’année dernière|cette année|l",
    "’année prochaineseconde|secondesheure|heuresjour|jourssemaine|semainesmois|moistrimes",
    "tre|trimestresan|ansdentro de {0} {u}hace {0} {u}ahoraanteayer|ayer|hoy|mañana|pasado m",
    "añanala semana pasada|esta semana|la próxima semanael mes pasado|este mes|el próximo ",
    "mesel trimestre pasado|este trimestre|el próximo trimestreel año pasado|este año|el p",
    "róximo añosegundo|segundosminuto|minutoshora|horasdía|díassemana|semanasmes|mesesañ",
    "o|añostra {0} {u}{0} {u} faoral’altro ieri|ieri|oggi|domani|dopodomanisettimana scors",
    "a|questa settimana|settimana prossimamese scorso|questo mese|mese prossimotrimestre scor",
    "so|questo trimestre|trimestre prossimoanno scorso|quest’anno|anno prossimosecondo|seco",
    "ndiminuto|minutiora|oregiorno|giornisettimana|settimanemese|mesitrimestre|trimestrianno|",
    "anniem {0} {u}há {0} {u}agoraanteontem|ontem|hoje|amanhã|depois de amanhãsemana passa",
    "da|esta semana|próxima semanamês passado|este mês|próximo mêsúltimo trimestre|este",
    " trimestre|próximo trimestreano passado|este ano|próximo anodia|diasmês|mesesano|anos",
    "over {0} {u}{0} {u} geledennueergisteren|gisteren|vandaag|morgen|overmorgenvorige week|d",
    "eze week|volgende weekvorige maand|deze maand|volgende maandvorig kwartaal|dit kwartaal|",
    "volgend kwartaalvorig jaar|dit jaar|volgend jaarseconde|secondenminuut|minutenuur|uurdag",
    "|dagenweek|wekenmaand|maandenkwartaal|kwartalenjaar|jaarza {0} {u}{0} {u} temuterazprzed",
    "wczoraj|wczoraj|dzisiaj|jutro|pojutrzew zeszłym tygodniu|w tym tygodniu|w przyszłym ty",
    "godniuw zeszłym miesiącu|w tym miesiącu|w przyszłym miesiącuw zeszłym kwartale|w t",
    "ym kwartale|w przyszłym kwartalew zeszłym roku|w tym roku|w przyszłym rokusekundę|se",
    "kundy|sekund|sekundyminutę|minuty|minut|minutygodzinę|godziny|godzin|godzinydzień|dni",
    "|dni|dniatydzień|tygodnie|tygodni|tygodniamiesiąc|miesiące|miesięcy|miesiącakwarta",
    "ł|kwartały|kwartałów|kwartałurok|lata|lat|rokuчерез {0} {u}{0} {u} назад",
    "сейчаспозавчера|вчера|сегодня|завтра|послезавт",
    "рана прошлой неделе|на этой неделе|на следующей ",
    "неделев прошлом месяце|в этом месяце|в следующе",
    "м месяцев прошлом квартале|в этом квартале|в сле",
    "дующем кварталев прошлом году|в этом году|в след",
    "ующем годусекунду|секунды|секунд|секундыминуту",
    "|минуты|минут|минутычас|часа|часов|часадень|дня|",
    "дней|днянеделю|недели|недель|неделимесяц|месяц",
    "а|месяцев|месяцаквартал|квартала|кварталов|ква",
    "рталагод|года|лет|года{0} {u} томузаразпозавчора|у",
    "чора|сьогодні|завтра|післязавтраминулого тижня",
    "|цього тижня|наступного тижняминулого місяця|ць",
    "ого місяця|наступного місяцяминулого кварталу|",
    "цього кварталу|наступного кварталуторік|цього ",
    "року|наступного рокусекунду|секунди|секунд|сек",
    "ундихвилину|хвилини|хвилин|хвилинигодину|годин",
    "и|годин|годинидень|дні|днів|днятиждень|тижні|ти",
    "жнів|тижнямісяць|місяці|місяців|місяцяквартал|",
    "квартали|кварталів|кварталурік|роки|років|рокуp",
    "řed {0} {u}nynípředevčírem|včera|dnes|zítra|pozítříminulý týden|tento týden",
    "|příští týdenminulý měsíc|tento měsíc|příští měsícminulé čtvrtletí|to",
    "to čtvrtletí|příští čtvrtletíminulý rok|tento rok|příští roksekundu|sekundy",
    "|sekund|sekundyminutu|minuty|minut|minutyhodinu|hodiny|hodin|hodinyden|dny|dní|dnetýde",
    "n|týdny|týdnů|týdneměsíc|měsíce|měsíců|měsícečtvrtletírok|roky|let|rokuo ",
    "{0} {u}pred {0} {u}predvčerom|včera|dnes|zajtra|pozajtraminulý týždeň|tento týžd",
    "eň|budúci týždeňminulý mesiac|tento mesiac|budúci mesiacminulý štvrťrok|tento ",
    "štvrťrok|budúci štvrťrokminulý rok|tento rok|budúci roksekundu|sekundy|sekúnd|se",
    "kundyminútu|minúty|minút|minútyhodinu|hodiny|hodín|hodinydeň|dni|dní|dňatýžde",
    "ň|týždne|týždňov|týždňamesiac|mesiace|mesiacov|mesiacaštvrťrok|štvrťroky|š",
    "tvrťrokov|štvrťrokarok|roky|rokov|rokaprije {0} {u}sadprekjučer|jučer|danas|sutra|p",
    "rekosutraprošli tjedan|ovaj tjedan|sljedeći tjedanprošli mjesec|ovaj mjesec|sljedeći",
    " mjesecprošli kvartal|ovaj kvartal|sljedeći kvartalprošle godine|ove godine|sljedeće",
    " godinesekundu|sekunde|sekundi|sekundeminutu|minute|minuta|minutesat|sata|sati|satadan|d",
    "ana|dana|danatjedan|tjedna|tjedana|tjednamjesec|mjeseca|mjeseci|mjesecakvartal|kvartala|",
    "kvartala|kvartalagodinu|godine|godina|godineза {0} {u}пре {0} {u}садапрекј",
    "уче|јуче|данас|сутра|прекосутрапрошле недеље|ов",
    "е недеље|следеће недељепрошлог месеца|овог месе",
    "ца|следећег месецапрошлог квартала|овог кварта",
    "ла|следећег кварталапрошле године|ове године|сл",
    "едеће годинесекунду|секунде|секунди|секундемин",
    "ут|минута|минута|минутасат|сата|сати|сатадан|да",
    "на|дана|дананедељу|недеље|недеља|недељемесец|ме",
    "сеца|месеци|месецаквартал|квартала|квартала|кв",
    "арталагодину|године|година|годинеpeste {0} {u}acum {0} {u}",
    "acumalaltăieri|ieri|azi|mâine|poimâinesăptămâna trecută|săptămâna aceasta|săp",
    "tămâna viitoareluna trecută|luna aceasta|luna viitoaretrimestrul trecut|trimestrul ac",
    "esta|trimestrul viitoranul trecut|anul acesta|anul viitorsecundă|secundeminut|minuteor",
    "ă|orezi|zilesăptămână|săptămânilună|lunitrimestru|trimestrean|ani{0} {u} múlva",
    "{0} {u} ezelőttmosttegnapelőtt|tegnap|ma|holnap|holnaputánelőző hét|ez a hét|köv",
    "etkező hételőző hónap|ez a hónap|következő hónapelőző negyedév|ez a negyedé",
    "v|következő negyedévelőző év|ez az év|következő évmásodpercpercóranaphéthó",
    "napnegyedévév{0} {u} päästä{0} {u} sittennyttoissa päivänä|eilen|tänään|huome",
    "nna|ylihuomennaviime viikolla|tällä viikolla|ensi viikollaviime kuussa|tässä kuussa|",
    "ensi kuussaviime neljännesvuonna|tänä neljännesvuonna|ensi neljännesvuonnaviime vuo",
    "nna|tänä vuonna|ensi vuonnasekunnin|sekunninminuutin|minuutintunnin|tunninpäivän|pä",
    "ivänviikon|viikonkuukauden|kuukaudenneljännesvuoden|neljännesvuodenvuoden|vuodenom {0",
    "} {u}för {0} {u} sedani förrgår|i går|i dag|i morgon|i övermorgonförra veckan|denn",
    "a vecka|nästa veckaförra månaden|denna månad|nästa månadförra kvartalet|detta kva",
    "rtal|nästa kvartali fjol|i år|nästa årsekund|sekunderminut|minutertimme|timmardag|da",
    "garvecka|veckormånad|månaderkvartal|kvartalår|årfor {0} {u} sidennåi forgårs|i gå",
    "r|i dag|i morgen|i overmorgenforrige uke|denne uken|neste ukeforrige måned|denne måned",
    "en|neste månedforrige kvartal|dette kvartalet|neste kvartali fjor|i år|neste årminutt",
    "|minuttertime|timerdag|dageruke|ukermåned|månederkvartal|kvartalersidste uge|denne uge",
    "|næste ugesidste måned|denne måned|næste månedsidste kvartal|dette kvartal|næste k",
    "vartalsidste år|i år|næste årminut|minutterdag|dageuge|ugerσε {0} {u}πριν απ",
    "ό {0} {u}τώραπροχθές|χθες|σήμερα|αύριο|μεθαύριοπρο",
    "ηγούμενη εβδομάδα|αυτήν την εβδομάδα|επόμενη εβ",
    "δομάδαπροηγούμενος μήνας|αυτός ο μήνας|επόμενο",
    "ς μήναςπροηγούμενο τρίμηνο|τρέχον τρίμηνο|επόμ",
    "ενο τρίμηνοπέρυσι|φέτος|του χρόνουδευτερόλεπτο",
    "|δευτερόλεπταλεπτό|λεπτάώρα|ώρεςημέρα|ημέρεςεβ",
    "δομάδα|εβδομάδεςμήνα|μήνεςτρίμηνο|τρίμηναέτος|",
    "έτη{0} {u} sonra{0} {u} önceşimdievvelsi gün|dün|bugün|yarın|öbür güngeçen ",
    "hafta|bu hafta|gelecek haftageçen ay|bu ay|gelecek aygeçen çeyrek|bu çeyrek|gelecek ",
    "çeyrekgeçen yıl|bu yıl|gelecek yılsaniyedakikasaatgünhaftaayçeyrekyılخلال {0",
    "} {u}قبل {0} {u}الآنأول أمس|أمس|اليوم|غدًا|بعد الغدال",
    "أسبوع الماضي|هذا الأسبوع|الأسبوع القادمالشهر ال",
    "ماضي|هذا الشهر|الشهر القادمالربع الأخير|هذا الر",
    "بع|الربع القادمالسنة الماضية|هذه السنة|السنة ال",
    "قادمةثانية|ثوانٍدقيقة|دقائقساعة|ساعاتيوم|أيامأ",
    "سبوع|أسابيعشهر|أشهرربع سنة|أرباع سنةسنة|سنواتבע",
    "וד {0} {u}לפני {0} {u}עכשיושלשום|אתמול|היום|מחר|מחרתיי",
    "םהשבוע שעבר|השבוע|השבוע הבאהחודש שעבר|החודש|החו",
    "דש הבאהרבעון הקודם|רבעון זה|הרבעון הבאהשנה שעבר",
    "ה|השנה|השנה הבאהשנייה|שניותדקה|דקותשעה|שעותיום|",
    "ימיםשבוע|שבועותחודש|חודשיםרבעון|רבעוניםשנה|שני",
    "ם{0} {u} में{0} {u} पहलेअबबीता परसों|कल|आज|",
    "कल|परसोंपिछला सप्ताह|यह सप्ताह|अ",
    "गला सप्ताहपिछला माह|यह माह|अगला म",
    "ाहपिछली तिमाही|यह तिमाही|अगली ति",
    "माहीपिछला वर्ष|यह वर्ष|अगला वर्ष",
    "सेकंडमिनटघंटेदिनसप्ताहमहीनेति",
    "माहीवर्षในอีก {0} {u}{0} {u}ที่ผ่านมาขณ",
    "ะนี้เมื่อวานซืน|เมื่อวาน|วันนี",
    "้|พรุ่งนี้|มะรืนนี้สัปดาห์ที่แ",
    "ล้ว|สัปดาห์นี้|สัปดาห์หน้าเดือ",
    "นที่แล้ว|เดือนนี้|เดือนหน้าไตร",
    "มาสที่แล้ว|ไตรมาสนี้|ไตรมาสหน้",
    "าปีที่แล้ว|ปีนี้|ปีหน้าวินาทีน",
    "าทีชั่วโมงวันสัปดาห์เดือนไตรม",
    "าสปีsau {0} {u} nữa{0} {u} trướcbây giờHôm kia|Hôm qua|Hôm nay|Ngày ",
    "mai|Ngày kiatuần trước|tuần này|tuần sautháng trước|tháng này|tháng sa",
    "uquý trước|quý này|quý saunăm ngoái|năm nay|năm saugiâyphútgiờngàytuần",
    "thángquýnămdalam {0} {u}{0} {u} yang lalusekarangkemarin lusa|kemarin|hari ini|besok|",
    "lusaminggu lalu|minggu ini|minggu depanbulan lalu|bulan ini|bulan berikutnyakuartal lalu",
    "|kuartal ini|kuartal berikutnyatahun lalu|tahun ini|tahun depandetikmenitjamhariminggubu",
    "lankuartaltahun{0} {u} lalukelmarin|semalam|hari ini|esok|lusabulan lalu|bulan ini|bulan",
    " depansuku tahun lalu|suku tahun ini|suku tahun depanminitsuku tahun{0} {u}後{0} {u}前",
    "今一昨日|昨日|今日|明日|明後日先週|今週|来週先月|今月|来月前",
    "四半期|今四半期|翌四半期昨年|今年|来年秒分時間日週間か月四半",
    "期年{0}{u} 후{0}{u} 전지금그저께|어제|오늘|내일|모레지난주|이번 ",
    "주|다음 주지난달|이번 달|다음 달지난 분기|이번 분기|다음 분기",
    "작년|올해|내년초분시간일주개월분기년{0}{u}后{0}{u}前现在前天|昨",
    "天|今天|明天|后天上周|本周|下周上个月|本月|下个月上季度|本季",
    "度|下季度去年|今年|明年秒钟分钟小时天周个月个季度現在前天|昨",
    "天|今天|明天|後天上週|本週|下週上個月|這個月|下個月上一季|這",
    "一季|下一季分鐘小時週個月季d’aquí a {0} {u}fa {0} {u}araabans-d’ahir|a",
    "hir|avui|demà|demà passatla setmana passada|aquesta setmana|la setmana que veel mes pa",
    "ssat|aquest mes|el mes que veel trimestre passat|aquest trimestre|el trimestre que vel",
    "’any passat|enguany|l’any que vesegon|segonsminut|minutshora|horesdia|diessetmana|se",
    "tmanesmes|mesosany|anysслед {0} {u}преди {0} {u}сегазавчера|вчер",
    "а|днес|утре|вдругиденминалата седмица|тази седм",
    "ица|следващата седмицаминалия месец|този месец|",
    "следващия месецминалото тримесечие|това тримес",
    "ечие|следващото тримесечиеминалата година|тази",
    " година|следващата годинасекунда|секундиминута",
    "|минутичас|часаден|дниседмица|седмицимесец|мес",
    "ецатримесечие|тримесечиягодина|годиниpo {0} {u}prieš",
    " {0} {u}dabaružvakar|vakar|šiandien|rytoj|porytpraėjusią savaitę|šią savaitę|kit",
    "ą savaitępraėjusį mėnesį|šį mėnesį|kitą mėnesįpraėjusį ketvirtį|šį ket",
    "virtį|kitą ketvirtįpraėjusiais metais|šiais metais|kitais metaissekundės|sekundži",
    "ų|sekundžių|sekundėsminutės|minučių|minučių|minutėsvalandos|valandų|valandų|",
    "valandosdienos|dienų|dienų|dienossavaitės|savaičių|savaičių|savaitėsmėnesio|mė",
    "nesių|mėnesių|mėnesioketvirčio|ketvirčių|ketvirčių|ketvirčiometų|metų|metų|",
    "metų",
);

static EN: RelativeLocale = RelativeLocale {
    future: Span(0, 10), past: Span(10, 21),
    units: [Span(178, 192), Span(192, 206), Span(206, 216), Span(216, 224),
        Span(224, 234), Span(234, 246), Span(246, 262), Span(262, 272)],
    now: Span(21, 24), days: Span(24, 50), weeks: Span(50, 79),
    months: Span(79, 111), quarters: Span(111, 149), years: Span(149, 178),
};

static DE: RelativeLocale = RelativeLocale {
    future: Span(0, 10), past: Span(272, 283),
    units: [Span(499, 515), Span(515, 529), Span(529, 543), Span(543, 552),
        Span(552, 564), Span(564, 577), Span(577, 594), Span(594, 605)],
    now: Span(283, 288), days: Span(288, 331), weeks: Span(331, 370),
    months: Span(370, 412), quarters: Span(412, 460), years: Span(460, 499),
};

static FR: RelativeLocale = RelativeLocale {
    future: Span(605, 617), past: Span(617, 631),
    units: [Span(898, 914), Span(192, 206), Span(914, 926), Span(926, 936),
        Span(936, 952), Span(952, 961), Span(961, 981), Span(981, 987)],
    now: Span(631, 641), days: Span(641, 691), weeks: Span(691, 746),
    months: Span(746, 789), quarters: Span(789, 844), years: Span(844, 898),
};

static ES: RelativeLocale = RelativeLocale {
    future: Span(987, 1004), past: Span(1004, 1016),
    units: [Span(1243, 1259), Span(1259, 1273), Span(1273, 1283), Span(1283, 1293),
        Span(1293, 1307), Span(1307, 1316), Span(961, 981), Span(1316, 1326)],
    now: Span(1016, 1021), days: Span(1021, 1061), weeks: Span(1061, 1108),
    months: Span(1108, 1146), quarters: Span(1146, 1202), years: Span(1202, 1243),
};

static IT: RelativeLocale = RelativeLocale {
    future: Span(1326, 1337), past: Span(1337, 1347),
    units: [Span(1571, 1586), Span(1586, 1599), Span(1599, 1606), Span(1606, 1619),
        Span(1619, 1638), Span(1638, 1647), Span(1647, 1666), Span(1666, 1675)],
    now: Span(1347, 1350), days: Span(1350, 1392), weeks: Span(1392, 1444),
    months: Span(1444, 1481), quarters: Span(1481, 1533), years: Span(1533, 1571),
};

static PT: RelativeLocale = RelativeLocale {
    future: Span(1675, 1685), past: Span(1685, 1696),
    units: [Span(1243, 1259), Span(1259, 1273), Span(1273, 1283), Span(1909, 1917),
        Span(1293, 1307), Span(1917, 1927), Span(961, 981), Span(1927, 1935)],
    now: Span(1696, 1701), days: Span(1701, 1747), weeks: Span(1747, 1789),
    months: Span(1789, 1825), quarters: Span(1825, 1876), years: Span(1876, 1909),
};

static NL: RelativeLocale = RelativeLocale {
    future: Span(1935, 1947), past: Span(1947, 1962),
    units: [Span(2159, 2175), Span(2175, 2189), Span(2189, 2196), Span(2196, 2205),
        Span(2205, 2215), Span(2215, 2228), Span(2228, 2246), Span(2246, 2255)],
    now: Span(1962, 1964), days: Span(1964, 2010), weeks: Span(2010, 2045),
    months: Span(2045, 2083), quarters: Span(2083, 2127), years: Span(2127, 2159),
};

static PL: RelativeLocale = RelativeLocale {
    future: Span(2255, 2265), past: Span(2265, 2277),
    units: [Span(2540, 2571), Span(2571, 2598), Span(2598, 2629), Span(2629, 2648),
        Span(2648, 2682), Span(2682, 2720), Span(2720, 2760), Span(2760, 2777)],
    now: Span(2277, 2282), days: Span(2282, 2325), weeks: Span(2325, 2381),
    months: Span(2381, 2440), quarters: Span(2440, 2496), years: Span(2496, 2540),
};

static RU: RelativeLocale = RelativeLocale {
    future: Span(2777, 2795), past: Span(2795, 2813),
    units: [Span(3271, 3328), Span(3328, 3377), Span(3377, 3412), Span(3412, 3443),
        Span(3443, 3494), Span(3494, 3545), Span(3545, 3612), Span(3612, 3643)],
    now: Span(2813, 2825), days: Span(2825, 2905), weeks: Span(2905, 3001),
    months: Span(3001, 3091), quarters: Span(3091, 3193), years: Span(3193, 3271),
};

static UK: RelativeLocale = RelativeLocale {
    future: Span(2777, 2795), past: Span(3643, 3659),
    units: [Span(4078, 4135), Span(4135, 4192), Span(4192, 4241), Span(4241, 4272),
        Span(4272, 4321), Span(4321, 4374), Span(4374, 4441), Span(4441, 4476)],
    now: Span(3659, 3669), days: Span(3669, 3751), weeks: Span(3751, 3832),
    months: Span(3832, 3919), quarters: Span(3919, 4018), years: Span(4018, 4078),
};

static CS: RelativeLocale = RelativeLocale {
    future: Span(2255, 2265), past: Span(4476, 4489),
    units: [Span(4726, 4756), Span(4756, 4782), Span(4782, 4808), Span(4808, 4824),
        Span(4824, 4852), Span(4852, 4887), Span(4887, 4898), Span(4898, 4915)],
    now: Span(4489, 4494), days: Span(4494, 4538), weeks: Span(4538, 4583),
    months: Span(4583, 4631), quarters: Span(4631, 4690), years: Span(4690, 4726),
};

static SK: RelativeLocale = RelativeLocale {
    future: Span(4915, 4924), past: Span(4924, 4936),
    units: [Span(5155, 5186), Span(5186, 5216), Span(5216, 5243), Span(5243, 5261),
        Span(5261, 5300), Span(5300, 5331), Span(5331, 5378), Span(5378, 5397)],
    now: Span(2277, 2282), days: Span(4936, 4975), weeks: Span(4975, 5026),
    months: Span(5026, 5068), quarters: Span(5068, 5122), years: Span(5122, 5155),
};

static HR: RelativeLocale = RelativeLocale {
    future: Span(2255, 2265), past: Span(5397, 5410),
    units: [Span(5627, 5658), Span(5658, 5685), Span(5685, 5703), Span(5703, 5721),
        Span(5721, 5749), Span(5749, 5779), Span(5779, 5813), Span(5813, 5840)],
    now: Span(5410, 5413), days: Span(5413, 5453), weeks: Span(5453, 5496),
    months: Span(5496, 5539), quarters: Span(5539, 5585), years: Span(5585, 5627),
};

static SR: RelativeLocale = RelativeLocale {
    future: Span(5840, 5852), past: Span(5852, 5866),
    units: [Span(6258, 6317), Span(6317, 6366), Span(6366, 6399), Span(6399, 6432),
        Span(6432, 6483), Span(6483, 6532), Span(6532, 6597), Span(6597, 6648)],
    now: Span(5866, 5874), days: Span(5874, 5942), weeks: Span(5942, 6015),
    months: Span(6015, 6094), quarters: Span(6094, 6185), years: Span(6185, 6258),
};

static RO: RelativeLocale = RelativeLocale {
    future: Span(6648, 6661), past: Span(6661, 6673),
    units: [Span(6906, 6922), Span(6922, 6934), Span(6934, 6942), Span(6942, 6949),
        Span(6949, 6975), Span(6975, 6985), Span(6985, 7004), Span(7004, 7010)],
    now: Span(6673, 6677), days: Span(6677, 6714), weeks: Span(6714, 6778),
    months: Span(6778, 6818), quarters: Span(6818, 6871), years: Span(6871, 6906),
};

static HU: RelativeLocale = RelativeLocale {
    future: Span(7010, 7024), past: Span(7024, 7040),
    units: [Span(7260, 7270), Span(7270, 7274), Span(7274, 7278), Span(7278, 7281),
        Span(7281, 7285), Span(7285, 7291), Span(7291, 7300), Span(7300, 7303)],
    now: Span(7040, 7044), days: Span(7044, 7085), weeks: Span(7085, 7124),
    months: Span(7124, 7169), quarters: Span(7169, 7223), years: Span(7223, 7260),
};

static FI: RelativeLocale = RelativeLocale {
    future: Span(7303, 7320), past: Span(7320, 7334),
    units: [Span(7581, 7598), Span(7598, 7615), Span(7615, 7628), Span(7628, 7645),
        Span(7645, 7658), Span(7658, 7677), Span(7677, 7710), Span(7710, 7723)],
    now: Span(7334, 7337), days: Span(7337, 7391), weeks: Span(7391, 7436),
    months: Span(7436, 7475), quarters: Span(7475, 7543), years: Span(7543, 7581),
};

static SV: RelativeLocale = RelativeLocale {
    future: Span(7723, 7733), past: Span(7733, 7751),
    units: [Span(7946, 7961), Span(7961, 7974), Span(7974, 7986), Span(7986, 7995),
        Span(7995, 8007), Span(8007, 8022), Span(8022, 8037), Span(8037, 8044)],
    now: Span(1962, 1964), days: Span(7751, 7798), weeks: Span(7798, 7836),
    months: Span(7836, 7878), quarters: Span(7878, 7923), years: Span(7923, 7946),
};

static NB: RelativeLocale = RelativeLocale {
    future: Span(7723, 7733), past: Span(8044, 8061),
    units: [Span(7946, 7961), Span(8250, 8265), Span(8265, 8275), Span(8275, 8284),
        Span(8284, 8292), Span(8292, 8307), Span(8307, 8324), Span(8037, 8044)],
    now: Span(8061, 8064), days: Span(8064, 8109), weeks: Span(8109, 8141),
    months: Span(8141, 8183), quarters: Span(8183, 8228), years: Span(8228, 8250),
};

static DA: RelativeLocale = RelativeLocale {
    future: Span(7723, 7733), past: Span(8044, 8061),
    units: [Span(7946, 7961), Span(8465, 8479), Span(8265, 8275), Span(8479, 8487),
        Span(8487, 8495), Span(8292, 8307), Span(8307, 8324), Span(8037, 8044)],
    now: Span(1962, 1964), days: Span(8064, 8109), weeks: Span(8324, 8355),
    months: Span(8355, 8395), quarters: Span(8395, 8438), years: Span(8438, 8465),
};

static EL: RelativeLocale = RelativeLocale {
    future: Span(8495, 8507), past: Span(8507, 8530),
    units: [Span(8934, 8983), Span(8983, 9004), Span(9004, 9019), Span(9019, 9042),
        Span(9042, 9077), Span(9077, 9096), Span(9096, 9125), Span(9125, 9140)],
    now: Span(8530, 8538), days: Span(8538, 8602), weeks: Span(8602, 8708),
    months: Span(8708, 8796), quarters: Span(8796, 8891), years: Span(8891, 8934),
};

static TR: RelativeLocale = RelativeLocale {
    future: Span(9140, 9153), past: Span(9153, 9166),
    units: [Span(9349, 9355), Span(9355, 9361), Span(9361, 9365), Span(9365, 9369),
        Span(9369, 9374), Span(9374, 9376), Span(9376, 9383), Span(9383, 9387)],
    now: Span(9166, 9172), days: Span(9172, 9215), weeks: Span(9215, 9250),
    months: Span(9250, 9276), quarters: Span(9276, 9317), years: Span(9317, 9349),
};

static AR: RelativeLocale = RelativeLocale {
    future: Span(9387, 9403), past: Span(9403, 9417),
    units: [Span(9757, 9778), Span(9778, 9799), Span(9799, 9818), Span(9818, 9833),
        Span(9833, 9856), Span(9856, 9871), Span(9871, 9902), Span(9902, 9919)],
    now: Span(9417, 9425), days: Span(9425, 9481), weeks: Span(9481, 9558),
    months: Span(9558, 9623), quarters: Span(9623, 9688), years: Span(9688, 9757),
};

static HE: RelativeLocale = RelativeLocale {
    future: Span(9919, 9935), past: Span(9935, 9951),
    units: [Span(10214, 10235), Span(10235, 10250), Span(10250, 10265), Span(10265, 10280),
        Span(10280, 10301), Span(10301, 10322), Span(10322, 10347), Span(10347, 10362)],
    now: Span(9951, 9961), days: Span(9961, 10013), weeks: Span(10013, 10061),
    months: Span(10061, 10109), quarters: Span(10109, 10168), years: Span(10168, 10214),
};

static HI: RelativeLocale = RelativeLocale {
    future: Span(10362, 10379), past: Span(10379, 10399),
    units: [Span(10793, 10808), Span(10808, 10820), Span(10820, 10832), Span(10832, 10841),
        Span(10841, 10859), Span(10859, 10874), Span(10874, 10892), Span(10892, 10904)],
    now: Span(10399, 10405), days: Span(10405, 10470), weeks: Span(10470, 10562),
    months: Span(10562, 10627), quarters: Span(10627, 10719), years: Span(10719, 10793),
};

static TH: RelativeLocale = RelativeLocale {
    future: Span(10904, 10927), past: Span(10927, 10961),
    units: [Span(11462, 11480), Span(11480, 11492), Span(11492, 11513), Span(11513, 11522),
        Span(11522, 11543), Span(11543, 11558), Span(11558, 11576), Span(11576, 11582)],
    now: Span(10961, 10979), days: Span(10979, 11106), weeks: Span(11106, 11213),
    months: Span(11213, 11302), quarters: Span(11302, 11400), years: Span(11400, 11462),
};

static VI: RelativeLocale = RelativeLocale {
    future: Span(11582, 11599), past: Span(11599, 11615),
    units: [Span(11808, 11813), Span(11813, 11818), Span(11818, 11823), Span(11823, 11828),
        Span(11828, 11834), Span(11834, 11840), Span(11840, 11844), Span(11844, 11848)],
    now: Span(11615, 11625), days: Span(11625, 11671), weeks: Span(11671, 11709),
    months: Span(11709, 11747), quarters: Span(11747, 11779), years: Span(11779, 11808),
};

static ID: RelativeLocale = RelativeLocale {
    future: Span(11848, 11861), past: Span(11861, 11878),
    units: [Span(12073, 12078), Span(12078, 12083), Span(12083, 12086), Span(12086, 12090),
        Span(12090, 12096), Span(12096, 12101), Span(12101, 12108), Span(12108, 12113)],
    now: Span(11878, 11886), days: Span(11886, 11926), weeks: Span(11926, 11961),
    months: Span(11961, 11998), quarters: Span(11998, 12041), years: Span(12041, 12073),
};

static MS: RelativeLocale = RelativeLocale {
    future: Span(11848, 11861), past: Span(12113, 12125),
    units: [Span(9361, 9365), Span(12239, 12244), Span(12083, 12086), Span(12086, 12090),
        Span(12090, 12096), Span(12096, 12101), Span(12244, 12254), Span(12108, 12113)],
    now: Span(11878, 11886), days: Span(12125, 12160), weeks: Span(11926, 11961),
    months: Span(12160, 12192), quarters: Span(12192, 12239), years: Span(12041, 12073),
};

static JA: RelativeLocale = RelativeLocale {
    future: Span(12254, 12264), past: Span(12264, 12274),
    units: [Span(12415, 12418), Span(12418, 12421), Span(12421, 12427), Span(12427, 12430),
        Span(12430, 12436), Span(12436, 12442), Span(12442, 12451), Span(12451, 12454)],
    now: Span(12274, 12277), days: Span(12277, 12317), weeks: Span(12317, 12337),
    months: Span(12337, 12357), quarters: Span(12357, 12395), years: Span(12395, 12415),
};

static KO: RelativeLocale = RelativeLocale {
    future: Span(12454, 12464), past: Span(12464, 12474),
    units: [Span(12640, 12643), Span(12643, 12646), Span(12646, 12652), Span(12652, 12655),
        Span(12655, 12658), Span(12658, 12664), Span(12664, 12670), Span(12670, 12673)],
    now: Span(12474, 12480), days: Span(12480, 12517), weeks: Span(12517, 12548),
    months: Span(12548, 12579), quarters: Span(12579, 12620), years: Span(12620, 12640),
};

static ZH: RelativeLocale = RelativeLocale {
    future: Span(12673, 12682), past: Span(12682, 12691),
    units: [Span(12826, 12832), Span(12832, 12838), Span(12838, 12844), Span(12844, 12847),
        Span(12847, 12850), Span(12850, 12856), Span(12856, 12865), Span(12451, 12454)],
    now: Span(12691, 12697), days: Span(12697, 12731), weeks: Span(12731, 12751),
    months: Span(12751, 12777), quarters: Span(12777, 12806), years: Span(12806, 12826),
};

static ZH_HANT: RelativeLocale = RelativeLocale {
    future: Span(12254, 12264), past: Span(12264, 12274),
    units: [Span(12415, 12418), Span(12983, 12989), Span(12989, 12995), Span(12844, 12847),
        Span(12995, 12998), Span(12998, 13004), Span(13004, 13007), Span(12451, 12454)],
    now: Span(12865, 12871), days: Span(12871, 12905), weeks: Span(12905, 12925),
    months: Span(12925, 12954), quarters: Span(12954, 12983), years: Span(12806, 12826),
};

static CA: RelativeLocale = RelativeLocale {
    future: Span(13007, 13026), past: Span(13026, 13036),
    units: [Span(13265, 13277), Span(13277, 13289), Span(13289, 13299), Span(13299, 13307),
        Span(13307, 13323), Span(13323, 13332), Span(961, 981), Span(13332, 13340)],
    now: Span(13036, 13039), days: Span(13039, 13082), weeks: Span(13082, 13134),
    months: Span(13134, 13172), quarters: Span(13172, 13228), years: Span(13228, 13265),
};

static BG: RelativeLocale = RelativeLocale {
    future: Span(13340, 13356), past: Span(13356, 13374),
    units: [Span(13804, 13833), Span(13833, 13858), Span(13858, 13873), Span(13873, 13886),
        Span(13886, 13915), Span(13915, 13938), Span(13938, 13979), Span(13979, 14004)],
    now: Span(13374, 13382), days: Span(13382, 13444), weeks: Span(13444, 13535),
    months: Span(13535, 13610), quarters: Span(13610, 13719), years: Span(13719, 13804),
};

static LT: RelativeLocale = RelativeLocale {
    future: Span(14004, 14014), past: Span(14014, 14028),
    units: [Span(14265, 14308), Span(14308, 14345), Span(14345, 14380), Span(14380, 14407),
        Span(14407, 14448), Span(14448, 14485), Span(14485, 14530), Span(14530, 14553)],
    now: Span(14028, 14033), days: Span(14033, 14069), weeks: Span(14069, 14119),
    months: Span(14119, 14167), quarters: Span(14167, 14218), years: Span(14218, 14265),
};

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [(&str, &RelativeLocale); 36] = [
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

    const UNITS: [RelativeUnit; 8] = [
        RelativeUnit::Second,
        RelativeUnit::Minute,
        RelativeUnit::Hour,
        RelativeUnit::Day,
        RelativeUnit::Week,
        RelativeUnit::Month,
        RelativeUnit::Quarter,
        RelativeUnit::Year,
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
        assert_eq!(REL_POOL.len(), 14553);
        assert!(REL_POOL.len() < usize::from(u16::MAX));
        assert_eq!(core::mem::size_of::<RelativeLocale>(), 64);

        let mut digest = 0xcbf2_9ce4_8422_2325u64;

        for &(tag, loc) in &ALL {
            assert!(core::ptr::eq(lookup(tag), loc), "lookup mismatch for {tag}");

            for span in [loc.future, loc.past, loc.now, loc.days, loc.weeks, loc.months, loc.quarters, loc.years]
                .into_iter()
                .chain(loc.units)
            {
                assert!(span.0 <= span.1, "inverted span for {tag}");
                assert!(usize::from(span.1) <= REL_POOL.len(), "oob span for {tag}");
            }

            assert!(loc.future().contains("{0}") && loc.future().contains("{u}"));
            assert!(loc.past().contains("{0}") && loc.past().contains("{u}"));
            assert!(!pool_str(loc.now).is_empty());
            assert_eq!(pool_str(loc.days).split('|').count(), 5, "days count for {tag}");
            for span in [loc.weeks, loc.months, loc.quarters, loc.years] {
                assert_eq!(pool_str(span).split('|').count(), 3, "tri count for {tag}");
            }

            digest = fnv_str(digest, loc.future());
            digest = fnv_str(digest, loc.past());
            for (unit, span) in UNITS.into_iter().zip(loc.units) {
                let packed = pool_str(span);
                let count = packed.split('|').count();
                assert!(matches!(count, 1 | 2 | 4), "unit count {count} for {tag}");
                assert!(packed.split('|').all(|s| !s.is_empty()), "empty unit for {tag}");
                for cat in PluralCategory::ALL {
                    assert!(!loc.unit_noun(unit, cat).is_empty());
                }
                digest = fnv_str(digest, packed);
            }
            for span in [loc.now, loc.days, loc.weeks, loc.months, loc.quarters, loc.years] {
                digest = fnv_str(digest, pool_str(span));
            }
        }

        assert_eq!(digest, 0x8244a7f3638d6f03);
    }

    #[test]
    fn unit_noun_and_auto_term_branches() {
        for cat in PluralCategory::ALL {
            assert_eq!(select_unit_noun("日", cat), "日");
            assert_eq!(select_unit_noun("", cat), "");
            assert_eq!(select_unit_noun("a|b|c", cat), "a|b|c");
            assert_eq!(select_unit_noun("a|b|c|d|e", cat), "a|b|c|d|e");
            let expected_two = match cat {
                PluralCategory::One => "day",
                _ => "days",
            };
            assert_eq!(select_unit_noun("day|days", cat), expected_two);
            let expected_four = match cat {
                PluralCategory::One => "one",
                PluralCategory::Few => "few",
                PluralCategory::Many => "many",
                _ => "other",
            };
            assert_eq!(select_unit_noun("one|few|many|other", cat), expected_four);
        }

        assert_eq!(RU.unit_noun(RelativeUnit::Day, PluralCategory::One), "день");
        assert_eq!(RU.unit_noun(RelativeUnit::Day, PluralCategory::Few), "дня");
        assert_eq!(RU.unit_noun(RelativeUnit::Day, PluralCategory::Many), "дней");
        assert_eq!(RU.unit_noun(RelativeUnit::Day, PluralCategory::Other), "дня");

        assert_eq!(EN.auto_term(0, RelativeUnit::Second), Some("now"));
        assert_eq!(EN.auto_term(1, RelativeUnit::Second), None);
        assert_eq!(EN.auto_term(0, RelativeUnit::Minute), None);
        assert_eq!(EN.auto_term(-2, RelativeUnit::Day), None);
        assert_eq!(EN.auto_term(-1, RelativeUnit::Day), Some("yesterday"));
        assert_eq!(EN.auto_term(0, RelativeUnit::Day), Some("today"));
        assert_eq!(EN.auto_term(1, RelativeUnit::Day), Some("tomorrow"));
        assert_eq!(EN.auto_term(2, RelativeUnit::Day), None);
        assert_eq!(EN.auto_term(i64::MIN, RelativeUnit::Day), None);
        assert_eq!(DE.auto_term(-2, RelativeUnit::Day), Some("vorgestern"));
        assert_eq!(DE.auto_term(2, RelativeUnit::Day), Some("übermorgen"));
        assert_eq!(EN.auto_term(-1, RelativeUnit::Week), Some("last week"));
        assert_eq!(EN.auto_term(0, RelativeUnit::Month), Some("this month"));
        assert_eq!(EN.auto_term(1, RelativeUnit::Quarter), Some("next quarter"));
        assert_eq!(EN.auto_term(1, RelativeUnit::Year), Some("next year"));

        assert!(core::ptr::eq(lookup("zh-Hant"), &ZH_HANT));
        assert!(core::ptr::eq(lookup("zh-TW"), &ZH_HANT));
        assert!(core::ptr::eq(lookup("zh-CN"), &ZH));
        assert!(core::ptr::eq(lookup("nn"), &NB));
        assert!(core::ptr::eq(lookup("iw"), &HE));
        assert!(core::ptr::eq(lookup("in"), &ID));
        assert!(core::ptr::eq(lookup("aaaaaaaaa"), &EN));
        assert!(core::ptr::eq(lookup("日本語"), &EN));
    }
}
