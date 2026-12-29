//! ISO 15924 representative character samples and preferred OpenType script tags for Fontconfig
//! fallback queries.

use crate::fonts::locale::Script;

/// Returns the representative Fontconfig `FC_CHARSET` sample string for `script`, if known.
pub fn script_sample(script: Script) -> Option<&'static str> {
    let idx = SCRIPT_SAMPLE_TAGS.binary_search(&script.to_bytes()).ok()?;
    let start = usize::from(SCRIPT_SAMPLE_OFFS[idx]);
    let end = usize::from(SCRIPT_SAMPLE_OFFS[idx + 1]);
    std::str::from_utf8(&SCRIPT_SAMPLE_POOL[start..end]).ok()
}

const SCRIPT_SAMPLE_COUNT: usize = SCRIPT_SAMPLES.len();
const SCRIPT_SAMPLE_POOL_LEN: usize = total_sample_bytes();

const fn total_sample_bytes() -> usize {
    let mut sum = 0;
    let mut i = 0;
    while i < SCRIPT_SAMPLE_COUNT {
        sum += SCRIPT_SAMPLES[i].1.len();
        i += 1;
    }
    sum
}

const fn pack_tags() -> [[u8; 4]; SCRIPT_SAMPLE_COUNT] {
    let mut out = [[0u8; 4]; SCRIPT_SAMPLE_COUNT];
    let mut i = 0;
    while i < SCRIPT_SAMPLE_COUNT {
        let tag = SCRIPT_SAMPLES[i].0;
        if i > 0 {
            assert!(
                u32::from_be_bytes(SCRIPT_SAMPLES[i - 1].0) < u32::from_be_bytes(tag),
                "SCRIPT_SAMPLES must be strictly sorted",
            );
        }
        out[i] = tag;
        i += 1;
    }
    out
}

const fn pack_offs() -> [u16; SCRIPT_SAMPLE_COUNT + 1] {
    let mut out = [0u16; SCRIPT_SAMPLE_COUNT + 1];
    let mut pos = 0;
    let mut i = 0;
    while i < SCRIPT_SAMPLE_COUNT {
        let len = SCRIPT_SAMPLES[i].1.len();
        assert!(len > 0, "script sample must be non-empty");
        assert!(pos <= u16::MAX as usize, "script sample pool exceeds u16::MAX");
        out[i] = pos as u16;
        pos += len;
        i += 1;
    }
    assert!(pos == SCRIPT_SAMPLE_POOL_LEN, "script sample offset length mismatch");
    assert!(pos <= u16::MAX as usize, "script sample pool exceeds u16::MAX");
    out[i] = pos as u16;
    out
}

const fn pack_pool() -> [u8; SCRIPT_SAMPLE_POOL_LEN] {
    let mut out = [0u8; SCRIPT_SAMPLE_POOL_LEN];
    let mut pos = 0;
    let mut i = 0;
    while i < SCRIPT_SAMPLE_COUNT {
        let bytes = SCRIPT_SAMPLES[i].1.as_bytes();
        let mut j = 0;
        while j < bytes.len() {
            out[pos] = bytes[j];
            pos += 1;
            j += 1;
        }
        i += 1;
    }
    assert!(pos == SCRIPT_SAMPLE_POOL_LEN, "script sample pool length mismatch");
    out
}

// Relocation-free `.rodata` backing derived at compile time from `SCRIPT_SAMPLES` so production
// binaries emit a single packed table with zero `.data.rel.ro` pointer relocations.
static SCRIPT_SAMPLE_TAGS: [[u8; 4]; SCRIPT_SAMPLE_COUNT] = pack_tags();
static SCRIPT_SAMPLE_OFFS: [u16; SCRIPT_SAMPLE_COUNT + 1] = pack_offs();
static SCRIPT_SAMPLE_POOL: [u8; SCRIPT_SAMPLE_POOL_LEN] = pack_pool();

const _: () = {
    let tags = pack_tags();
    let offs = pack_offs();
    let pool = pack_pool();
    let mut i = 0;
    while i < SCRIPT_SAMPLE_COUNT {
        let (tag, sample) = SCRIPT_SAMPLES[i];
        assert!(u32::from_be_bytes(tags[i]) == u32::from_be_bytes(tag));
        let start = offs[i] as usize;
        let end = offs[i + 1] as usize;
        let slice = pool.as_slice().split_at(end).0.split_at(start).1;
        let Ok(decoded) = std::str::from_utf8(slice) else {
            panic!("packed script sample is not valid UTF-8");
        };
        let actual = decoded.as_bytes();
        let expected = sample.as_bytes();
        assert!(actual.len() == expected.len());
        let mut j = 0;
        while j < expected.len() {
            assert!(actual[j] == expected[j], "packed script sample byte mismatch");
            j += 1;
        }
        i += 1;
    }
};

/// Returns the preferred OpenType layout script tag for `script` when picking a fallback font, so
/// shaping-capable fonts beat broad-coverage fallback fonts without script layout (such as GNU
/// Unifont or Zawgyi).
#[inline]
pub(crate) fn preferred_otlayout_tag(script: Script) -> Option<&'static str> {
    match script.to_bytes() {
        [b'A', b'r', b'a', b'b'] => Some("arab"),
        [b'M', b'y', b'm', b'r'] => Some("mym2"),
        _ => None,
    }
}

/// Returns a default Fontconfig `FC_LANG` tag when a script fallback query carries no canonical
/// locale, preventing `FcDefaultSubstitute` from ranking fonts matching the process locale (such as
/// `en`) ahead of dedicated script fonts.
#[inline]
pub(crate) fn default_script_lang(script: Script) -> Option<&'static str> {
    match script.to_bytes() {
        [b'M', b'y', b'm', b'r'] => Some("my"),
        _ => None,
    }
}
/// Complete 161-script ISO 15924 representative sample table (using ordinary letters for `Arab`
/// and `Hebr` instead of leading marks/cantillation so Fontconfig matches real text fonts).
pub const SCRIPT_SAMPLES: &[([u8; 4], &str)] = &[
    (*b"Adlm", "𞤀𞤁𞤂𞤃"), (*b"Aghb", "𐔰𐔱𐔲𐔳"), (*b"Ahom", "𑜀𑜁𑜂𑜃"), (*b"Arab", "ابتثجحخدذرزسشصضطظعغفقكلمنهوي"),
    (*b"Armi", "𐡀𐡁𐡂𐡃"), (*b"Armn", "ԱԲԳԴ"), (*b"Avst", "𐬀𐬁𐬂𐬃"), (*b"Bali", "\u{1b00}\u{1b01}\u{1b02}\u{1b03}ᬄᬅ"),
    (*b"Bamu", "ꚠꚡꚢꚣ"), (*b"Bass", "𖫐𖫑𖫒𖫓"), (*b"Batk", "ᯀᯁᯂᯃ"), (*b"Beng", "ঀ\u{981}ংঃঅআইঈ"),
    (*b"Bhks", "𑰀𑰁𑰂𑰃"), (*b"Bopo", "˪˫ㄅㄆㄇㄈ"), (*b"Brah", "𑀀\u{11001}𑀂𑀃𑀄𑀅"), (*b"Brai", "⠀⠁⠂⠃"),
    (*b"Bugi", "ᨀᨁᨂᨃ"), (*b"Buhd", "ᝀᝁᝂᝃ"), (*b"Cakm", "\u{11100}\u{11101}\u{11102}𑄃𑄄"), (*b"Cans", "᐀ᐁᐂᐃ"),
    (*b"Cari", "𐊠𐊡𐊢𐊣"), (*b"Cham", "ꨀꨁꨂꨃ"), (*b"Cher", "ᎠᎡᎢᎣ"), (*b"Chrs", "𐾰𐾱𐾲𐾳"),
    (*b"Copt", "ϢϣϤϥ"), (*b"Cpmn", "𒾐𒾑𒾒𒾓"), (*b"Cprt", "𐠀𐠁𐠂𐠃"), (*b"Cyrl", "ЀЁЂЃЄЅІЇ"),
    (*b"Deva", "\u{900}\u{901}\u{902}ःऄअआइ"), (*b"Diak", "𑤀𑤁𑤂𑤃"), (*b"Dogr", "𑠀𑠁𑠂𑠃"), (*b"Dsrt", "𐐀𐐁𐐂𐐃"),
    (*b"Dupl", "𛰀𛰁𛰂𛰃"), (*b"Egyp", "𓀀𓀁𓀂𓀃"), (*b"Elba", "𐔀𐔁𐔂𐔃"), (*b"Elym", "𐿠𐿡𐿢𐿣"),
    (*b"Ethi", "ሀሁሂሃሄህሆሇ"), (*b"Geor", "ႠႡႢႣႤႥႦႧ"), (*b"Glag", "ⰀⰁⰂⰃ"), (*b"Gong", "𑵠𑵡𑵢𑵣"),
    (*b"Gonm", "𑴀𑴁𑴂𑴃"), (*b"Goth", "𐌰𐌱𐌲𐌳"), (*b"Gran", "\u{11300}\u{11301}𑌂𑌃𑌅"), (*b"Grek", "ͰͱͲͳ͵Ͷͷͺ"),
    (*b"Gujr", "\u{a81}\u{a82}ઃઅઆઇ"), (*b"Guru", "\u{a01}\u{a02}ਃਅਆਇ"), (*b"Hang", "가"), (*b"Hani", "今"),
    (*b"Hano", "ᜠᜡᜢᜣ"), (*b"Hatr", "𐣠𐣡𐣢𐣣"), (*b"Hebr", "אבגדהוזחטיכלמנסעפצקרשת"), (*b"Hira", "ぁあぃいぅうぇえ"),
    (*b"Hluw", "𔐀𔐁𔐂𔐃"), (*b"Hmng", "𖬀𖬁𖬂𖬃"), (*b"Hmnp", "𞄀𞄁𞄂𞄃"), (*b"Hung", "𐲀𐲁𐲂𐲃"),
    (*b"Ital", "𐌀𐌁𐌂𐌃"), (*b"Java", "\u{a980}\u{a981}\u{a982}ꦃꦄ"), (*b"Kali", "꤀꤁꤂꤃"), (*b"Kana", "ァアィイゥウェエ"),
    (*b"Kawi", "\u{11f00}\u{11f01}𑼂𑼃𑼄"), (*b"Khar", "𐨀\u{10a01}\u{10a02}𐨐"), (*b"Khmr", "កខគឃងចឆជ"), (*b"Khoj", "𑈀𑈁𑈂𑈃"),
    (*b"Kits", "\u{16fe4}𘬀𘬁𘬂"), (*b"Knda", "ಀ\u{c81}ಂಃ಄ಅಆಇ"), (*b"Kthi", "\u{11080}\u{11081}𑂂𑂃"), (*b"Lana", "ᨠᨡᨢᨣ"),
    (*b"Laoo", "ກຂຄຆງຈຉຊ"), (*b"Latn", "abcdefgABCDEFG"), (*b"Lepc", "ᰀᰁᰂᰃ"), (*b"Limb", "ᤀᤁᤂᤃ"),
    (*b"Lina", "𐘀𐘁𐘂𐘃"), (*b"Linb", "𐀀𐀁𐀂𐀃"), (*b"Lisu", "ꓐꓑꓒꓓ"), (*b"Lyci", "𐊀𐊁𐊂𐊃"),
    (*b"Lydi", "𐤠𐤡𐤢𐤣"), (*b"Mahj", "𑅐𑅑𑅒𑅓"), (*b"Maka", "𑻠𑻡𑻢𑻣"), (*b"Mand", "ࡀࡁࡂࡃ"),
    (*b"Mani", "𐫀𐫁𐫂𐫃"), (*b"Marc", "𑱰𑱱𑱲𑱳"), (*b"Medf", "𖹀𖹁𖹂𖹃"), (*b"Mend", "𞠀𞠁𞠂𞠃"),
    (*b"Merc", "𐦠𐦡𐦢𐦣"), (*b"Mero", "𐦀𐦁𐦂𐦃"), (*b"Mlym", "\u{d00}\u{d01}ംഃഄഅആഇ"), (*b"Modi", "𑘀𑘁𑘂𑘃"),
    (*b"Mong", "᠀᠁᠄᠆᠐᠑᠒"), (*b"Mroo", "𖩀𖩁𖩂𖩃"), (*b"Mtei", "ꫠꫡꫢꫣ"), (*b"Mult", "𑊀𑊁𑊂𑊃"),
    (*b"Mymr", "ကခဂဃငစဆဇ"), (*b"Nagm", "𞓐𞓑𞓒𞓓"), (*b"Nand", "𑦠𑦡𑦢𑦣"), (*b"Narb", "𐪀𐪁𐪂𐪃"),
    (*b"Nbat", "𐢀𐢁𐢂𐢃"), (*b"Newa", "𑐀𑐁𑐂𑐃"), (*b"Nkoo", "߀߁߂߃"), (*b"Nshu", "𖿡𛅰𛅱𛅲"),
    (*b"Ogam", "\u{1680}ᚁᚂᚃ"), (*b"Olck", "᱐᱑᱒᱓"), (*b"Orkh", "𐰀𐰁𐰂𐰃"), (*b"Orya", "\u{b01}ଂଃଅଆଇ"),
    (*b"Osge", "𐒰𐒱𐒲𐒳"), (*b"Osma", "𐒀𐒁𐒂𐒃"), (*b"Ougr", "𐽰𐽱𐽲𐽳"), (*b"Palm", "𐡠𐡡𐡢𐡣"),
    (*b"Pauc", "𑫀𑫁𑫂𑫃"), (*b"Perm", "𐍐𐍑𐍒𐍓"), (*b"Phag", "ꡀꡁꡂꡃ"), (*b"Phli", "𐭠𐭡𐭢𐭣"),
    (*b"Phlp", "𐮀𐮁𐮂𐮃"), (*b"Phnx", "𐤀𐤁𐤂𐤃"), (*b"Plrd", "𖼀𖼁𖼂𖼃"), (*b"Prti", "𐭀𐭁𐭂𐭃"),
    (*b"Rjng", "ꤰꤱꤲꤳ"), (*b"Rohg", "𐴀𐴁𐴂𐴃"), (*b"Runr", "ᚠᚡᚢᚣ"), (*b"Samr", "ࠀࠁࠂࠃ"),
    (*b"Sarb", "𐩠𐩡𐩢𐩣"), (*b"Saur", "ꢀꢁꢂꢃ"), (*b"Sgnw", "𝠀𝠁𝠂𝠃"), (*b"Shaw", "𐑐𐑑𐑒𐑓"),
    (*b"Shrd", "\u{11180}\u{11181}𑆂𑆃"), (*b"Sidd", "𑖀𑖁𑖂𑖃"), (*b"Sind", "𑊰𑊱𑊲𑊳"), (*b"Sinh", "\u{d81}ංඃඅආඇ"),
    (*b"Sogd", "𐼰𐼱𐼲𐼳"), (*b"Sogo", "𐼀𐼁𐼂𐼃"), (*b"Sora", "𑃐𑃑𑃒𑃓"), (*b"Soyo", "𑩐\u{11a51}\u{11a52}𑩗"),
    (*b"Sund", "\u{1b80}\u{1b81}ᮂᮃ"), (*b"Sylo", "ꠀꠁ\u{a802}ꠃ"), (*b"Syrc", "܀܁܂܃ܐ"), (*b"Tagb", "ᝠᝡᝢᝣ"),
    (*b"Takr", "𑚀𑚁𑚂𑚃"), (*b"Tale", "ᥐᥑᥒᥓ"), (*b"Talu", "ᦀᦁᦂᦃ"), (*b"Taml", "\u{b82}ஃஅஆஇஈ"),
    (*b"Tang", "𖿠𗀀𗀁𗀂"), (*b"Tavt", "ꪀꪁꪂꪃ"), (*b"Telu", "\u{c00}ఁంఃఅఆ"), (*b"Tfng", "ⴰⴱⴲⴳ"),
    (*b"Tglg", "ᜀᜁᜂᜃ"), (*b"Thaa", "ހށނރ"), (*b"Thai", "กขฃคฅฆงจ"), (*b"Tibt", "ༀ༁༂༃༄༅༆༇"),
    (*b"Tirh", "𑒀𑒁𑒂𑒃"), (*b"Tnsa", "𖩰𖩱𖩲𖩳"), (*b"Toto", "𞊐𞊑𞊒𞊓"), (*b"Ugar", "𐎀𐎁𐎂𐎃"),
    (*b"Vaii", "ꔀꔁꔂꔃ"), (*b"Vith", "𐕰𐕱𐕲𐕳"), (*b"Wara", "𑢠𑢡𑢢𑢣"), (*b"Wcho", "𞋀𞋁𞋂𞋃"),
    (*b"Xpeo", "𐎠𐎡𐎢𐎣"), (*b"Xsux", "𒀀𒀁𒀂𒀃"), (*b"Yezi", "𐺀𐺁𐺂𐺃"), (*b"Yiii", "ꀀꀁꀂꀃ"),
    (*b"Zanb", "𑨀\u{11a01}\u{11a02}𑨋"),
];
