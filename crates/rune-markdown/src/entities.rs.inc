// Full WHATWG HTML5 named character reference table (2,125 entries, strictly sorted).
// Names omit `&` and `;` and use block-32 split-stream front-coding:
// - `NAME_HEADERS[i]` packs `(shared << 4) | (suffix_len - 1).min(15)` (`shared <= 15`).
// - `NAME_SUFFIXES` stores concatenated suffixes; when a header's low nibble is `15`,
//   a leading byte gives the exact `suffix_len` (`16..=31`).
// - `NAME_BLOCK_OFFSETS[b]` gives the byte offset of entry `b * 32` in `NAME_SUFFIXES`.

const ENTITY_COUNT: usize = 2125;
const NAME_BLOCK_SIZE: usize = 32;
const NAME_BLOCK_COUNT: usize = ENTITY_COUNT.div_ceil(NAME_BLOCK_SIZE);

static NAME_HEADERS: [u8; ENTITY_COUNT] = [
    4, 17, 20, 20, 19, 32, 17, 20, 19, 19, 17, 19, 33, 27, 19, 18, 35, 20, 18, 8, 33, 50, 17, 21,
    39, 33, 17, 18, 19, 18, 20, 3, 3, 20, 32, 63, 36, 20, 35, 34, 36, 18, 21, 38, 17, 17, 23, 100,
    99, 100, 31, 63, 164, 19, 80, 38, 50, 59, 33, 53, 47, 19, 18, 17, 5, 1, 37, 18, 18, 18, 20, 33,
    34, 20, 32, 17, 49, 17, 30, 178, 216, 180, 180, 51, 42, 18, 32, 50, 52, 47, 98, 134, 104, 169,
    162, 123, 15, 169, 105, 178, 102, 136, 106, 38, 146, 150, 68, 78, 136, 133, 226, 77, 149, 242,
    66, 116, 68, 18, 35, 2, 17, 20, 20, 34, 32, 18, 17, 20, 6, 19, 45, 94, 19, 33, 21, 19, 84, 55,
    18, 33, 17, 18, 20, 41, 2, 17, 31, 110, 18, 35, 39, 18, 3, 16, 19, 80, 20, 20, 34, 32, 3, 17,
    16, 18, 26, 195, 120, 118, 115, 121, 116, 18, 16, 5, 19, 32, 19, 17, 26, 18, 43, 18, 35, 26, 68,
    3, 19, 18, 20, 19, 32, 18, 2, 20, 16, 34, 54, 36, 17, 52, 71, 43, 148, 19, 33, 33, 18, 20, 19,
    33, 4, 32, 17, 18, 18, 35, 19, 3, 18, 19, 20, 32, 17, 18, 3, 3, 16, 20, 35, 33, 39, 33, 20, 35,
    32, 30, 83, 146, 153, 70, 76, 106, 133, 226, 68, 73, 149, 66, 116, 117, 86, 194, 196, 75, 104,
    101, 14, 69, 162, 68, 73, 45, 72, 70, 67, 73, 68, 17, 16, 39, 20, 27, 137, 73, 72, 137, 73, 33,
    43, 89, 18, 32, 35, 16, 2, 17, 25, 38, 2, 23, 18, 18, 16, 3, 20, 20, 35, 32, 31, 137, 181, 140,
    47, 103, 36, 17, 21, 45, 33, 32, 56, 68, 63, 54, 67, 132, 68, 54, 164, 168, 15, 163, 169, 164,
    59, 116, 59, 242, 244, 81, 116, 118, 115, 121, 116, 63, 151, 55, 180, 185, 61, 75, 243, 245, 59,
    244, 181, 246, 68, 148, 85, 180, 15, 180, 85, 180, 52, 132, 136, 132, 58, 18, 20, 16, 4, 20, 19,
    32, 20, 17, 20, 19, 34, 36, 18, 31, 148, 16, 18, 35, 20, 50, 18, 21, 8, 130, 74, 7, 17, 17, 17,
    16, 23, 27, 33, 16, 37, 132, 137, 132, 34, 36, 54, 161, 18, 32, 3, 17, 18, 18, 4, 17, 20, 33,
    33, 65, 5, 35, 32, 16, 43, 137, 124, 17, 17, 31, 99, 162, 168, 86, 92, 122, 149, 242, 84, 82,
    132, 133, 102, 210, 212, 91, 120, 117, 210, 85, 178, 84, 3, 41, 25, 18, 32, 25, 5, 33, 20, 20,
    16, 35, 35, 34, 32, 17, 28, 88, 89, 86, 19, 25, 18, 18, 35, 107, 101, 196, 133, 228, 100, 18, 3,
    17, 50, 100, 37, 132, 137, 132, 52, 32, 32, 52, 132, 50, 4, 19, 19, 33, 17, 32, 20, 35, 32, 17,
    23, 49, 39, 53, 19, 84, 88, 84, 3, 23, 18, 35, 5, 33, 67, 19, 50, 19, 32, 20, 17, 20, 19, 22,
    99, 146, 90, 34, 83, 19, 33, 21, 114, 120, 40, 42, 34, 84, 36, 40, 13, 89, 33, 66, 19, 18, 20,
    18, 4, 18, 17, 19, 80, 17, 35, 48, 70, 131, 136, 132, 57, 17, 18, 18, 20, 4, 19, 17, 18, 18, 2,
    16, 3, 18, 3, 18, 18, 20, 19, 32, 17, 18, 18, 18, 3, 20, 20, 32, 18, 28, 33, 17, 18, 18, 5, 20,
    16, 32, 32, 34, 34, 32, 19, 16, 2, 20, 21, 49, 34, 19, 49, 32, 17, 50, 48, 52, 48, 32, 48, 49,
    50, 97, 112, 112, 112, 112, 112, 112, 112, 49, 81, 112, 50, 64, 51, 19, 3, 16, 32, 35, 32, 33,
    33, 35, 97, 19, 18, 32, 34, 81, 20, 18, 22, 34, 3, 22, 70, 68, 66, 113, 35, 50, 97, 18, 67, 19,
    32, 19, 5, 96, 36, 34, 35, 33, 48, 51, 17, 20, 66, 65, 51, 67, 68, 52, 66, 59, 177, 52, 50, 52,
    20, 26, 85, 87, 211, 211, 212, 49, 34, 64, 4, 34, 17, 51, 33, 18, 32, 50, 35, 34, 64, 64, 64,
    48, 64, 64, 64, 64, 49, 64, 64, 64, 48, 64, 64, 64, 64, 64, 64, 50, 49, 64, 4, 64, 48, 64, 64,
    64, 64, 52, 51, 52, 49, 64, 64, 64, 48, 64, 64, 64, 64, 64, 64, 20, 19, 35, 18, 34, 33, 64, 33,
    64, 67, 18, 5, 33, 64, 64, 80, 5, 32, 50, 52, 50, 65, 50, 48, 34, 49, 19, 50, 35, 34, 34, 81,
    18, 19, 36, 33, 68, 17, 18, 34, 83, 32, 17, 3, 48, 65, 74, 180, 97, 112, 114, 115, 115, 48, 52,
    50, 51, 19, 82, 19, 80, 96, 34, 80, 48, 65, 69, 98, 33, 66, 50, 33, 50, 48, 65, 4, 34, 18, 33,
    64, 48, 64, 19, 21, 96, 34, 49, 35, 96, 32, 52, 50, 65, 50, 49, 48, 35, 96, 55, 115, 82, 84, 50,
    58, 164, 34, 34, 7, 34, 20, 3, 18, 20, 35, 33, 33, 64, 21, 34, 20, 32, 16, 36, 49, 36, 17, 34,
    36, 20, 32, 19, 64, 18, 66, 115, 64, 32, 36, 34, 2, 50, 102, 50, 18, 20, 50, 20, 33, 32, 49, 82,
    52, 51, 53, 43, 38, 73, 74, 180, 22, 35, 50, 18, 48, 33, 35, 19, 33, 64, 19, 34, 6, 18, 37, 4,
    33, 20, 35, 20, 33, 64, 35, 32, 18, 16, 19, 32, 16, 35, 32, 50, 16, 37, 32, 32, 50, 19, 34, 82,
    80, 33, 65, 80, 2, 33, 19, 33, 18, 65, 34, 33, 66, 64, 20, 51, 34, 54, 115, 35, 50, 49, 81, 37,
    19, 34, 18, 34, 33, 17, 32, 18, 33, 18, 34, 40, 11, 12, 17, 20, 20, 34, 50, 32, 19, 19, 18, 34,
    34, 18, 18, 35, 48, 64, 22, 20, 80, 80, 80, 80, 80, 65, 80, 65, 80, 80, 65, 65, 5, 65, 49, 34,
    18, 1, 32, 20, 34, 80, 32, 20, 19, 32, 18, 16, 32, 32, 48, 52, 32, 49, 50, 96, 112, 48, 65, 17,
    16, 32, 19, 18, 1, 32, 32, 32, 17, 33, 67, 32, 48, 64, 34, 18, 19, 18, 33, 64, 64, 16, 33, 49,
    34, 35, 36, 38, 65, 50, 53, 84, 51, 50, 23, 33, 3, 20, 33, 35, 35, 48, 66, 64, 18, 19, 20, 98,
    35, 35, 17, 22, 52, 19, 35, 42, 73, 33, 35, 18, 35, 35, 20, 35, 5, 16, 34, 32, 3, 34, 17, 32,
    20, 16, 35, 49, 35, 34, 19, 19, 49, 67, 67, 49, 33, 34, 16, 35, 34, 82, 35, 32, 50, 52, 67, 52,
    51, 18, 34, 33, 3, 19, 20, 18, 33, 64, 66, 64, 80, 64, 16, 35, 19, 33, 4, 32, 17, 19, 18, 18,
    35, 19, 4, 80, 20, 32, 17, 20, 18, 18, 18, 18, 4, 33, 35, 19, 16, 32, 18, 20, 37, 35, 35, 33,
    64, 65, 32, 34, 33, 64, 81, 65, 65, 65, 65, 66, 65, 32, 50, 48, 64, 19, 34, 35, 5, 49, 66, 96,
    20, 35, 49, 33, 32, 18, 34, 80, 36, 52, 33, 16, 38, 147, 74, 177, 73, 73, 224, 151, 153, 73, 32,
    32, 48, 52, 32, 49, 5, 96, 112, 48, 65, 54, 66, 68, 99, 66, 66, 20, 35, 32, 16, 32, 19, 64, 80,
    34, 18, 16, 34, 37, 35, 34, 20, 35, 99, 17, 33, 67, 2, 48, 64, 34, 19, 49, 34, 42, 137, 69, 73,
    42, 148, 34, 48, 50, 36, 35, 50, 32, 51, 48, 18, 65, 19, 37, 34, 80, 32, 34, 20, 33, 2, 33, 64,
    64, 33, 49, 80, 35, 16, 33, 49, 34, 35, 35, 35, 36, 35, 48, 64, 64, 22, 51, 23, 33, 4, 18, 33,
    48, 66, 32, 50, 99, 9, 97, 35, 20, 32, 19, 27, 17, 17, 19, 32, 50, 50, 50, 34, 80, 80, 96, 18,
    33, 20, 20, 33, 16, 18, 35, 16, 37, 34, 2, 32, 48, 9, 89, 32, 32, 48, 25, 20, 35, 19, 35, 33,
    32, 48, 49, 49, 51, 34, 81, 112, 18, 34, 80, 18, 50, 35, 34, 82, 33, 32, 19, 16, 34, 5, 64, 81,
    34, 35, 35, 49, 35, 96, 17, 17, 32, 48, 64, 68, 48, 34, 32, 48, 19, 34, 34, 16, 32, 48, 32, 18,
    19, 32, 34, 33, 32, 9, 89, 48, 64, 68, 48, 64, 34, 32, 49, 80, 18, 18, 32, 49, 80, 82, 81, 96,
    96, 49, 81, 96, 96, 18, 68, 65, 64, 36, 32, 50, 48, 4, 81, 19, 34, 80, 80, 40, 34, 80, 17, 50,
    48, 48, 38, 103, 33, 64, 80, 34, 34, 36, 81, 33, 64, 64, 66, 113, 144, 49, 81, 48, 64, 4, 66,
    113, 144, 18, 35, 33, 42, 209, 148, 225, 16, 32, 50, 49, 20, 35, 33, 35, 33, 48, 36, 35, 48, 48,
    66, 35, 51, 34, 19, 35, 64, 6, 35, 1, 20, 33, 18, 64, 32, 19, 35, 33, 33, 35, 19, 19, 32, 18,
    35, 32, 19, 32, 18, 19, 34, 51, 34, 32, 19, 34, 36, 48, 50, 3, 18, 34, 34, 16, 34, 32, 49, 81,
    48, 48, 35, 33, 36, 32, 18, 35, 33, 20, 50, 97, 18, 19, 2, 48, 67, 50, 64, 48, 17, 20, 50, 5,
    48, 51, 17, 17, 48, 35, 34, 16, 38, 32, 20, 96, 65, 33, 67, 64, 66, 65, 80, 64, 65, 66, 66, 16,
    22, 33, 34, 16, 32, 33, 34, 2, 48, 69, 70, 65, 70, 82, 82, 66, 34, 80, 33, 49, 50, 33, 52, 67,
    67, 48, 65, 34, 35, 18, 32, 20, 2, 18, 18, 20, 18, 25, 66, 4, 81, 33, 4, 33, 35, 19, 18, 18, 50,
    34, 37, 33, 64, 64, 65, 34, 33, 65, 64, 81, 64, 65, 65, 65, 65, 66, 65, 64, 35, 49, 83, 4, 34,
    35, 80, 49, 66, 96, 20, 35, 49, 33, 32, 18, 36, 34, 80, 33, 18, 66, 67, 64, 33, 32, 20, 35, 32,
    19, 64, 80, 32, 48, 24, 13, 90, 193, 89, 151, 90, 89, 89, 33, 41, 19, 34, 32, 20, 99, 19, 19,
    49, 34, 34, 48, 50, 36, 18, 65, 37, 19, 20, 33, 32, 33, 49, 5, 20, 35, 33, 64, 64, 67, 21, 16,
    5, 19, 16, 32, 33, 50, 34, 32, 50, 34, 33, 49, 50, 37, 34, 32, 18, 64, 64, 19, 35, 64, 81, 3,
    33, 35, 37, 64, 33, 17, 50, 19, 35, 48, 37, 87, 32, 19, 80, 80, 32, 50, 48, 64, 48, 64, 48, 64,
    49, 51, 51, 19, 27, 50, 37, 3, 49, 32, 48, 64, 20, 32, 48, 65, 33, 20, 98, 48, 19, 80, 49, 80,
    34, 80, 82, 129, 64, 80, 82, 129, 32, 50, 80, 48, 19, 18, 35, 5, 35, 18, 64, 44, 130, 49, 17,
    48, 50, 48, 66, 51, 49, 64, 51, 51, 50, 97, 128, 98, 144, 65, 65, 80, 33, 69, 70, 65, 70, 82,
    82, 6, 32, 33, 32, 48, 48, 48, 48, 50, 66, 48, 66, 51, 81, 51, 51, 49, 64, 51, 50, 97, 128, 98,
    144, 65, 65, 80, 19, 35, 64, 81, 35, 4, 5, 32, 18, 20, 35, 32, 18, 20, 17, 20, 83, 49, 82, 80,
    40, 82, 50, 34, 50, 34, 19, 34, 80, 97, 80, 33, 18, 32, 50, 50, 48, 6, 33, 20, 19, 37, 131, 131,
    193, 128, 132, 209, 50, 48, 52, 51, 49, 51, 37, 18, 48, 34, 35, 19, 45, 121, 3, 18, 20, 33, 19,
    50, 19, 2, 19, 35, 34, 20, 32, 20, 19, 64, 34, 20, 97, 50, 34, 19, 32, 19, 33, 21, 40, 42, 148,
    34, 33, 64, 66, 39, 20, 97, 50, 34, 34, 3, 19, 35, 33, 64, 19, 33, 21, 3, 18, 64, 19, 20, 39,
    52, 54, 50, 64, 68, 48, 65, 52, 71, 192, 86, 192, 52, 74, 180, 17, 19, 17, 5, 49, 35, 35, 48,
    17, 19, 19, 64, 18, 19, 19, 18, 35, 80, 50, 80, 21, 4, 20, 49, 80, 35, 17, 18, 16, 16, 35, 18,
    3, 34, 33, 4, 17, 19, 34, 16, 19, 34, 18, 18, 19, 33, 50, 35, 19, 34, 18, 35, 20, 34, 18, 20, 5,
    48, 19, 32, 17, 17, 18, 18, 18, 18, 33, 5, 20, 32, 18, 20, 33, 17, 18, 21, 18, 18, 17, 33,
];

static NAME_SUFFIXES: [u8; 7935] = *b"\
AEligMPacutebrevecircyfrgravelphamacrndogonpfpplyFunctionringscrsigntildeumlBackslashrvwedcyecauser\
noullistafropfrevescrumpeqCHcyCOPYacutep\x11italDifferentialDyleyscaronedilirconintdotedillanterDot\
frhiircleDotMinusPlusTimes\x17lockwiseContourIntegral\x12seCurlyDoubleQuoteQuoteolonengruentinttour\
Integralpfroduct\x1DunterClockwiseContourIntegralrossscrupCupCapDDotrahdJcyScyZcyaggerrrshvcaronyel\
tafriacriticalAcuteDotubleAcuteGraveTildemondfferentialDopftDotEqual\x13ubleContourIntegralDotwnArr\
owLeftArrowRightArrowTeeongLeftArrow\x18DoubleLongLeftRightArrowRightArrowRightArrowTeeUpArrowDownA\
rrowVerticalBarwnArrowBarUpArrowBreveLeftRightVectorTeeVectorVectorBarRightTeeVectorVectorBarTeeArr\
owarrowscrtrokENGTHacutecaronircydotfrgraveElementmacrptySmallSquareVerySmallSquareogonpfpsilonqual\
TildeilibriumscrimtaumlxistsponentialEFcyfr\x10illedSmallSquareVerySmallSquareopfrAlluriertrfscrGJc\
yTammadbrevecedilircyGdotfrgopfreaterEqualLessFullEqualGreaterLessSlantEqualTildescrtHARDcyacektcir\
cfrilbertSpaceopfrizontalLinescrtrokumpDownHumpEqualIEcyJligOcyacutecircydotIfrgravemacrginaryIplie\
sntegralrsectionvisibleCommaTimesogonpftascrtildeukcymlJcircyfropfscrercyukcyKHcyJcyappacedilyfropf\
KscrLJcyTacutembdangplacetrfrrcaronedilyeftAngleBracketrrowBarRightArrowCeilingDoubleBracketwnTeeVe\
ctorVectorBarFloorRightArrowVectorTeeArrowVectorriangleBarEqualUpDownVectorTeeVectorVectorLeftUpVec\
torBarVectorBararrowrightarrowssEqualGreaterFullEqualGreaterLessSlantEqualTildefrleftarrowmidotongL\
eftArrowRightArrowRightArrowleftarrowrightarrowrightarrowpfwerLeftArrowRightArrowscrhtroktMapcyediu\
mSpacellintrfMfrinusPlusopfscruNJcyacutecaronedily\x12egativeMediumSpaceThickSpacenSpaceVeryThinSpa\
ce\x12stedGreaterGreaterLessLesswLinefroBreaknBreakingSpacepftCongruentupCap\x11DoubleVerticalBarEl\
ementqualTildexistsGreaterEqualFullEqual\x11NotGreaterGreaterLessSlantEqualTildeHumpDownHumpEqualLe\
ftTriangleBarEqualssEqualGreaterLessSlantEqualTilde\x14NestedGreaterGreaterLessLessPrecedesEqualSla\
ntEqualReverseElementightTriangleeBareEqualSquareSubsetEqualpersetetEqualubsetEqualcceedsEqual\x15N\
otSucceedsSlantEqualTildepersetEqualTildeEqualFullEqualTildeVerticalBarscrtildeuOEligacutecircydbla\
cfrgravemacregaicronopf\x13penCurlyDoubleQuoteQuoterscrlashtildemesumlverBarOverBraceketParenthesis\
PartialDcyfrhiilusMinusoincareplanepfrecedesEqualSlantEqualTildeimeoductportionalscriQUOTfropfscrRB\
arrEGacutengrrtlRcaronedilyeverseElementquilibriumUpEquilibriumfrho\x10ightAngleBracketrrowBarLeftA\
rrowCeilingDoubleBracketwnTeeVectorVectorBarFloorTeeArrowVectorriangleBarEqualUpDownVectorTeeVector\
VectorBarVectorBararrowRopfundImpliesrightarrowscrhuleDelayedSHCHcycyOFTcyacutecaronedilircyfrhortD\
ownArrowLeftArrowRightArrowUpArrowigmamallCircleopfqrtuareIntersectionSubsetEqualpersetEqualUnionsc\
rStarubsetEqualcceedsEqualSlantEqualTildehThatmpersetEqualsetTHORNRADESHcycyabucaronedilyfrherefore\
taickSpacenSpaceildeEqualFullEqualTildeTopfripleDotscrtrokUacuterrocirbrcyevecircydblacfrgravemacrn\
derBarraceketParenthesisionPlusogonpfpArrowBarDownArrowDownArrowEquilibriumTeeArrowarrowdownarrowUp\
perLeftArrowRightArrowsilonringscrtildeumlVDashbarcydashleerbarticalBarLineSeparatorTildeyThinSpace\
fropfscrvdashWcircedgefropfscrXfriXopfscrYAcyIcyUcyacutecircyfropfscrumlZHcyacutecaronydoteroWidthS\
pacetafropfscraacutebrevecEdircuteyeligfafrgravelefsymphphamacrlgpndanddslopevgelemsdaabcdefghrtvbd\
sphtzarrogonaopfpEacireidosproxeqringscrtympeqtildeumlwconintintbNotackcongepsilonprimesimeqrveewed\
gebrktbrkcongydquobecausemptyvpsirnoutahweenfrigcapircupodotplustimessqcuptartriangledownupuplusvee\
wedgekarowlacklozengesquaretriangledownleftrightnkk124blk34ocknequivotopfttomwtiexDLRlrHDUduULRlrVH\
LRhlrboxdLRboxdlrhDUduminusplustimesuLRlrvHLRhlrprimerevevbarscremiimeolbhsubullbulletmpEeqcacutepa\
ndbrcupcapupdotsretoncapsronedilircupssmdotedilmptyvnterdotfrhcyeckmarkiircirEceqlearrowleftrightdR\
Sastcircdashefnintmidscirlubsuitoloneqmmatpfnlementxesngdotintpfrodysrcrarrossscrubepetdotudarrlrep\
rsclarrppbrcapcapupdotorsrarrmlyeqprecsuccveewedgerenvearrowleftrightveewedcwconintintylctydArrHara\
ggerlethrrshvbkarowlaccaronydaggerrrotseqegltamptyvfishtrharlriamondsuitsegammasindivideontimesonxj\
cylcornropollarpfteqdotminusplussquareublebarwedgewnarrowdownarrowsharpoonleftrightrbkarowcornropsc\
ryoltroktdotrifuarrhardwanglezcyigrarreDDototacutestercaronircolonydotefDotrgravesdotlinterslsdotma\
crptysetvsp134engspogonpfparsllussilonvqcircolonsimlantgtrlessualsestivDDvparslrDotarrscrdotimtahum\
lroxclistpectationexponentialefallingdotseqcyemalefiligligligriligjliglatligtnsnofopfrallkvpartintr\
ac123456823534584556frac5878slownscrgElacutemmadpbrevecircydotelqqslantsccdotollesfrggimeljcyglEajn\
EapproxeqqsimopfravescrimeltccirdotlParquestrapproxrrdoteqlessqlesslesssimvertneqqnEhArrairsplfmilt\
rdcyrcirwbarcirceartsuitlliprconfrksearowwarowoarrmthtokleftarrowrightarrowpfrbarscrlashtrokybullph\
eniacutecircyiecyxclffrgraveiiintntnfinotajligmacrgelinepartthofpedncarefintieodottcalegersrcallarh\
kprodocygonpfiotaprodquestscrinEdotsvvtildeukcymljcircyfrmathopfscrercyukcykappavcedilyfrgreenhcyjc\
yopfscrlAarrrrtailBarrEgHaracuteemptyvgranmbdangdlepquorrbfsfshklpplsimtltailesbarrbrkracelbrackkes\
lducaronedililubydcaquorrdharusharsheftarrowtailharpoondownupleftarrowsrightarrowsharpoonssquigarro\
wthreetimesgqqslantscclesdotorgessapproxdoteqgtrqgtrgtrsimfishtloorrgEhardulblkjcylarrcornerhardtri\
midotoustachenEapproxlneqqsimoangrrbrkngleftarrowrightarrowmapstorightarrowoparrowleftrightparflust\
imeswastbarzengefparltrarrcornerhardmtrisaquocrlshimegqbuortroktccirdothreeimeslarrquestrPariefurds\
haruharvertneqqnEmDDotacrletesepstodownmapstoleftuprkercommaydasheasuredanglefrhoicrodastcirdotnusb\
dulcpdrnplusodelspfpscrtposultimapmapnGgtvnLeftarrowrightarrowltvRightarrowVDashdashablacutengpEido\
sproxturalsbspumpecapronedilongdotupydasheArrnearhkrowdotquivsearimxistsfrgEeqqslantssimtrhArrarrpa\
risdvjcylArrEarrdrenleftarrowrightarrowqqslantsssimtriemidopftinEdotvabcnivabcparallelsltolintrcuee\
npreceqrArrarrcwightarrowtriesccueerhortmidparallelimeqmidparqsubepeubEeseteqqcceqpEnsupeseteqqtgli\
ldelgrianglelefteqrightequmerospvDashHarrapdashgetinfinlArretrierArrtriesimwArrarhkrnwarrownearoSac\
utestcircydashblacivotsoldeligfcirrgonravethbarmintlarrcirrossinetmacregaicrondnusoopfparerplusrarr\
deroffmigoforslopevscrlasholtildemesasumlvbarparallelsimltcyercntiodpermilptenkfrhivmmatoneitchfork\
vlanckhkvusacirbcirdouemnsimtwomointintpfundrEapcueprecapproxcurlyeqeqnapproxeqqsimsimimesnEapsimod\
falarlinesurfptosimurelscriuncspqfrintopfprimescruaternionsintquesteqotrAarrrrtailBarrHaraceutedice\
mptyvngdelequorrapbfscfshklpplsimtlwtailionalsrbarrbrkracekkeslducaronedililubydcaldharquorshealine\
partsctgfishtloorrhardulovightarrowrightarrowtailharpoondownupleftarrowsharpoonsrightarrowssquigarr\
owthreetimesngsingdotseqlarrharmmoustachenmidoangrrbrkparflustimespargtpolintrarrsaquocrhqbuorsquor\
threeimesriefltriuluharxsacutebquocEaproncueedilircnEapsimpolintsimydotbeeArrarhkrowsectmiswartminu\
snxtfrownharpchcyyortmidparallelyigmafvmdoteqgElEneplusrarrlarrmallsetminusshpeparslsmidletesoftcyl\
barpfpadesuitrqcapsupssubeseteqpesetequareffrarrscretmnssmiletarftarfraightepsilonphinsubEdotedotmu\
ltnEeplusrarrseteqqneqqimubpccapproxcurlyeqeqnapproxeqqsimsuccsimmngp123EdotsubedothsolublarrmultnE\
eplusseteqqneqqimubpwArrarhkrownwarszligtargetubrkcaronedilydotelrecfrhere4foretasymvickapproxsimns\
pkapsimornildemesbardntoeapbotcirftopforksaprimeradeiangledownlefteqqrighteqdoteminusplussbtimepezi\
umscryhcytrokwixtoheadleftarrowrightarrowuArrHaracuterrbrcyevecircucydarrblacharfishtrgraveharlrblk\
lcornerroptrimacrlogonpfparrowdownarrowharpoonleftrightlussihlonuparrowsrcornerropingtriuscrtdotild\
erifuarrmlwanglevArrBarvDashangrtrepsilonkappanothingphiiroptorhosigmaubsetneqqpsetneqqthetariangle\
leftrightcydasheeveebareqlliprbartfrltrinsubpopfproprtriscrubnEepnEezigzagwcircedbargeqierpfropfpre\
athscrxcapircupxdtrifrhArrarrilArrarrmapnisodotpflustimerArrarrscrqcupuplustriveewedgeyacuteycircye\
nfricyopfscrucymlzacutecaronydoteetrftafrhcyigrarropfscrwjnj";

static NAME_BLOCK_OFFSETS: [u16; NAME_BLOCK_COUNT] = [
    0, 129, 343, 516, 718, 891, 1045, 1167, 1356, 1576, 1792, 2038, 2212, 2350, 2552, 2728, 2865,
    3022, 3157, 3262, 3333, 3438, 3573, 3629, 3698, 3791, 3886, 3990, 4096, 4234, 4325, 4428, 4529,
    4602, 4692, 4819, 4918, 5011, 5094, 5224, 5322, 5447, 5538, 5640, 5742, 5815, 5895, 5979, 6078,
    6175, 6260, 6342, 6452, 6535, 6623, 6780, 6870, 6969, 7039, 7141, 7217, 7315, 7446, 7567, 7694,
    7791, 7892,
];

static ENTITY_VALS: &str = "\
\u{00C6}&\u{00C1}\u{0102}\u{00C2}\u{0410}\u{1D504}\u{00C0}\u{0391}\u{0100}\u{2A53}\u{0104}\u{1D538}\
\u{2061}\u{00C5}\u{1D49C}\u{2254}\u{00C3}\u{00C4}\u{2216}\u{2AE7}\u{2306}\u{0411}\u{2235}\u{212C}\
\u{0392}\u{1D505}\u{1D539}\u{02D8}\u{224E}\u{0427}\u{00A9}\u{0106}\u{22D2}\u{2145}\u{212D}\u{010C}\
\u{00C7}\u{0108}\u{2230}\u{010A}\u{00B8}\u{00B7}\u{03A7}\u{2299}\u{2296}\u{2295}\u{2297}\u{2232}\
\u{201D}\u{2019}\u{2237}\u{2A74}\u{2261}\u{222F}\u{222E}\u{2102}\u{2210}\u{2233}\u{2A2F}\u{1D49E}\
\u{22D3}\u{224D}\u{2911}\u{0402}\u{0405}\u{040F}\u{2021}\u{21A1}\u{2AE4}\u{010E}\u{0414}\u{2207}\
\u{0394}\u{1D507}\u{00B4}\u{02D9}\u{02DD}`\u{02DC}\u{22C4}\u{2146}\u{1D53B}\u{00A8}\u{20DC}\u{2250}\
\u{21D3}\u{21D0}\u{21D4}\u{27F8}\u{27FA}\u{27F9}\u{21D2}\u{22A8}\u{21D1}\u{21D5}\u{2225}\u{2193}\
\u{2913}\u{21F5}\u{0311}\u{2950}\u{295E}\u{21BD}\u{2956}\u{295F}\u{21C1}\u{2957}\u{22A4}\u{21A7}\
\u{1D49F}\u{0110}\u{014A}\u{00D0}\u{00C9}\u{011A}\u{00CA}\u{042D}\u{0116}\u{1D508}\u{00C8}\u{2208}\
\u{0112}\u{25FB}\u{25AB}\u{0118}\u{1D53C}\u{0395}\u{2A75}\u{2242}\u{21CC}\u{2130}\u{2A73}\u{0397}\
\u{00CB}\u{2203}\u{2147}\u{0424}\u{1D509}\u{25FC}\u{25AA}\u{1D53D}\u{2200}\u{2131}\u{0403}>\u{0393}\
\u{03DC}\u{011E}\u{0122}\u{011C}\u{0413}\u{0120}\u{1D50A}\u{22D9}\u{1D53E}\u{2265}\u{22DB}\u{2267}\
\u{2AA2}\u{2277}\u{2A7E}\u{2273}\u{1D4A2}\u{226B}\u{042A}\u{02C7}^\u{0124}\u{210C}\u{210B}\u{210D}\
\u{2500}\u{0126}\u{224F}\u{0415}\u{0132}\u{0401}\u{00CD}\u{00CE}\u{0418}\u{0130}\u{2111}\u{00CC}\
\u{012A}\u{2148}\u{222C}\u{222B}\u{22C2}\u{2063}\u{2062}\u{012E}\u{1D540}\u{0399}\u{2110}\u{0128}\
\u{0406}\u{00CF}\u{0134}\u{0419}\u{1D50D}\u{1D541}\u{1D4A5}\u{0408}\u{0404}\u{0425}\u{040C}\u{039A}\
\u{0136}\u{041A}\u{1D50E}\u{1D542}\u{1D4A6}\u{0409}<\u{0139}\u{039B}\u{27EA}\u{2112}\u{219E}\
\u{013D}\u{013B}\u{041B}\u{27E8}\u{2190}\u{21E4}\u{21C6}\u{2308}\u{27E6}\u{2961}\u{21C3}\u{2959}\
\u{230A}\u{2194}\u{294E}\u{22A3}\u{21A4}\u{295A}\u{22B2}\u{29CF}\u{22B4}\u{2951}\u{2960}\u{21BF}\
\u{2958}\u{21BC}\u{2952}\u{22DA}\u{2266}\u{2276}\u{2AA1}\u{2A7D}\u{2272}\u{1D50F}\u{22D8}\u{21DA}\
\u{013F}\u{27F5}\u{27F7}\u{27F6}\u{1D543}\u{2199}\u{2198}\u{21B0}\u{0141}\u{226A}\u{2905}\u{041C}\
\u{205F}\u{2133}\u{1D510}\u{2213}\u{1D544}\u{039C}\u{040A}\u{0143}\u{0147}\u{0145}\u{041D}\u{200B}\
\n\u{1D511}\u{2060}\u{00A0}\u{2115}\u{2AEC}\u{2262}\u{226D}\u{2226}\u{2209}\u{2260}\u{2242}\u{0338}\
\u{2204}\u{226F}\u{2271}\u{2267}\u{0338}\u{226B}\u{0338}\u{2279}\u{2A7E}\u{0338}\u{2275}\u{224E}\
\u{0338}\u{224F}\u{0338}\u{22EA}\u{29CF}\u{0338}\u{22EC}\u{226E}\u{2270}\u{2278}\u{226A}\u{0338}\
\u{2A7D}\u{0338}\u{2274}\u{2AA2}\u{0338}\u{2AA1}\u{0338}\u{2280}\u{2AAF}\u{0338}\u{22E0}\u{220C}\
\u{22EB}\u{29D0}\u{0338}\u{22ED}\u{228F}\u{0338}\u{22E2}\u{2290}\u{0338}\u{22E3}\u{2282}\u{20D2}\
\u{2288}\u{2281}\u{2AB0}\u{0338}\u{22E1}\u{227F}\u{0338}\u{2283}\u{20D2}\u{2289}\u{2241}\u{2244}\
\u{2247}\u{2249}\u{2224}\u{1D4A9}\u{00D1}\u{039D}\u{0152}\u{00D3}\u{00D4}\u{041E}\u{0150}\u{1D512}\
\u{00D2}\u{014C}\u{03A9}\u{039F}\u{1D546}\u{201C}\u{2018}\u{2A54}\u{1D4AA}\u{00D8}\u{00D5}\u{2A37}\
\u{00D6}\u{203E}\u{23DE}\u{23B4}\u{23DC}\u{2202}\u{041F}\u{1D513}\u{03A6}\u{03A0}\u{00B1}\u{2119}\
\u{2ABB}\u{227A}\u{2AAF}\u{227C}\u{227E}\u{2033}\u{220F}\u{221D}\u{1D4AB}\u{03A8}\"\u{1D514}\
\u{211A}\u{1D4AC}\u{2910}\u{00AE}\u{0154}\u{27EB}\u{21A0}\u{2916}\u{0158}\u{0156}\u{0420}\u{211C}\
\u{220B}\u{21CB}\u{296F}\u{03A1}\u{27E9}\u{2192}\u{21E5}\u{21C4}\u{2309}\u{27E7}\u{295D}\u{21C2}\
\u{2955}\u{230B}\u{22A2}\u{21A6}\u{295B}\u{22B3}\u{29D0}\u{22B5}\u{294F}\u{295C}\u{21BE}\u{2954}\
\u{21C0}\u{2953}\u{211D}\u{2970}\u{21DB}\u{211B}\u{21B1}\u{29F4}\u{0429}\u{0428}\u{042C}\u{015A}\
\u{2ABC}\u{0160}\u{015E}\u{015C}\u{0421}\u{1D516}\u{2191}\u{03A3}\u{2218}\u{1D54A}\u{221A}\u{25A1}\
\u{2293}\u{228F}\u{2291}\u{2290}\u{2292}\u{2294}\u{1D4AE}\u{22C6}\u{22D0}\u{2286}\u{227B}\u{2AB0}\
\u{227D}\u{227F}\u{2211}\u{22D1}\u{2283}\u{2287}\u{00DE}\u{2122}\u{040B}\u{0426}\t\u{03A4}\u{0164}\
\u{0162}\u{0422}\u{1D517}\u{2234}\u{0398}\u{205F}\u{200A}\u{2009}\u{223C}\u{2243}\u{2245}\u{2248}\
\u{1D54B}\u{20DB}\u{1D4AF}\u{0166}\u{00DA}\u{219F}\u{2949}\u{040E}\u{016C}\u{00DB}\u{0423}\u{0170}\
\u{1D518}\u{00D9}\u{016A}_\u{23DF}\u{23B5}\u{23DD}\u{22C3}\u{228E}\u{0172}\u{1D54C}\u{2912}\u{21C5}\
\u{2195}\u{296E}\u{22A5}\u{21A5}\u{2196}\u{2197}\u{03D2}\u{03A5}\u{016E}\u{1D4B0}\u{0168}\u{00DC}\
\u{22AB}\u{2AEB}\u{0412}\u{22A9}\u{2AE6}\u{22C1}\u{2016}\u{2223}|\u{2758}\u{2240}\u{200A}\u{1D519}\
\u{1D54D}\u{1D4B1}\u{22AA}\u{0174}\u{22C0}\u{1D51A}\u{1D54E}\u{1D4B2}\u{1D51B}\u{039E}\u{1D54F}\
\u{1D4B3}\u{042F}\u{0407}\u{042E}\u{00DD}\u{0176}\u{042B}\u{1D51C}\u{1D550}\u{1D4B4}\u{0178}\
\u{0416}\u{0179}\u{017D}\u{0417}\u{017B}\u{0396}\u{2128}\u{2124}\u{1D4B5}\u{00E1}\u{0103}\u{223E}\
\u{223E}\u{0333}\u{223F}\u{00E2}\u{0430}\u{00E6}\u{1D51E}\u{00E0}\u{2135}\u{03B1}\u{0101}\u{2A3F}\
\u{2227}\u{2A55}\u{2A5C}\u{2A58}\u{2A5A}\u{2220}\u{29A4}\u{2221}\u{29A8}\u{29A9}\u{29AA}\u{29AB}\
\u{29AC}\u{29AD}\u{29AE}\u{29AF}\u{221F}\u{22BE}\u{299D}\u{2222}\u{237C}\u{0105}\u{1D552}\u{2A70}\
\u{2A6F}\u{224A}\u{224B}'\u{00E5}\u{1D4B6}*\u{00E3}\u{00E4}\u{2A11}\u{2AED}\u{224C}\u{03F6}\u{2035}\
\u{223D}\u{22CD}\u{22BD}\u{2305}\u{23B6}\u{0431}\u{201E}\u{29B0}\u{03B2}\u{2136}\u{226C}\u{1D51F}\
\u{25EF}\u{2A00}\u{2A01}\u{2A02}\u{2A06}\u{2605}\u{25BD}\u{25B3}\u{2A04}\u{290D}\u{29EB}\u{25B4}\
\u{25BE}\u{25C2}\u{25B8}\u{2423}\u{2592}\u{2591}\u{2593}\u{2588}=\u{20E5}\u{2261}\u{20E5}\u{2310}\
\u{1D553}\u{22C8}\u{2557}\u{2554}\u{2556}\u{2553}\u{2550}\u{2566}\u{2569}\u{2564}\u{2567}\u{255D}\
\u{255A}\u{255C}\u{2559}\u{2551}\u{256C}\u{2563}\u{2560}\u{256B}\u{2562}\u{255F}\u{29C9}\u{2555}\
\u{2552}\u{2510}\u{250C}\u{2565}\u{2568}\u{252C}\u{2534}\u{229F}\u{229E}\u{22A0}\u{255B}\u{2558}\
\u{2518}\u{2514}\u{2502}\u{256A}\u{2561}\u{255E}\u{253C}\u{2524}\u{251C}\u{00A6}\u{1D4B7}\u{204F}\\\
\u{29C5}\u{27C8}\u{2022}\u{2AAE}\u{0107}\u{2229}\u{2A44}\u{2A49}\u{2A4B}\u{2A47}\u{2A40}\u{2229}\
\u{FE00}\u{2041}\u{2A4D}\u{010D}\u{00E7}\u{0109}\u{2A4C}\u{2A50}\u{010B}\u{29B2}\u{00A2}\u{1D520}\
\u{0447}\u{2713}\u{03C7}\u{25CB}\u{29C3}\u{02C6}\u{2257}\u{21BA}\u{21BB}\u{24C8}\u{229B}\u{229A}\
\u{229D}\u{2A10}\u{2AEF}\u{29C2}\u{2663}:,@\u{2201}\u{2A6D}\u{1D554}\u{2117}\u{21B5}\u{2717}\
\u{1D4B8}\u{2ACF}\u{2AD1}\u{2AD0}\u{2AD2}\u{22EF}\u{2938}\u{2935}\u{22DE}\u{22DF}\u{21B6}\u{293D}\
\u{222A}\u{2A48}\u{2A46}\u{2A4A}\u{228D}\u{2A45}\u{222A}\u{FE00}\u{21B7}\u{293C}\u{22CE}\u{22CF}\
\u{00A4}\u{2231}\u{232D}\u{2965}\u{2020}\u{2138}\u{2010}\u{290F}\u{010F}\u{0434}\u{21CA}\u{2A77}\
\u{00B0}\u{03B4}\u{29B1}\u{297F}\u{1D521}\u{2666}\u{03DD}\u{22F2}\u{00F7}\u{22C7}\u{0452}\u{231E}\
\u{230D}$\u{1D555}\u{2251}\u{2238}\u{2214}\u{22A1}\u{231F}\u{230C}\u{1D4B9}\u{0455}\u{29F6}\u{0111}\
\u{22F1}\u{25BF}\u{29A6}\u{045F}\u{27FF}\u{00E9}\u{2A6E}\u{011B}\u{2256}\u{00EA}\u{2255}\u{044D}\
\u{0117}\u{2252}\u{1D522}\u{2A9A}\u{00E8}\u{2A96}\u{2A98}\u{2A99}\u{23E7}\u{2113}\u{2A95}\u{2A97}\
\u{0113}\u{2205}\u{2003}\u{2004}\u{2005}\u{014B}\u{2002}\u{0119}\u{1D556}\u{22D5}\u{29E3}\u{2A71}\
\u{03B5}\u{03F5}=\u{225F}\u{2A78}\u{29E5}\u{2253}\u{2971}\u{212F}\u{03B7}\u{00F0}\u{00EB}\u{20AC}!\
\u{0444}\u{2640}\u{FB03}\u{FB00}\u{FB04}\u{1D523}\u{FB01}fj\u{266D}\u{FB02}\u{25B1}\u{0192}\
\u{1D557}\u{22D4}\u{2AD9}\u{2A0D}\u{00BD}\u{2153}\u{00BC}\u{2155}\u{2159}\u{215B}\u{2154}\u{2156}\
\u{00BE}\u{2157}\u{215C}\u{2158}\u{215A}\u{215D}\u{215E}\u{2044}\u{2322}\u{1D4BB}\u{2A8C}\u{01F5}\
\u{03B3}\u{2A86}\u{011F}\u{011D}\u{0433}\u{0121}\u{2AA9}\u{2A80}\u{2A82}\u{2A84}\u{22DB}\u{FE00}\
\u{2A94}\u{1D524}\u{2137}\u{0453}\u{2A92}\u{2AA5}\u{2AA4}\u{2269}\u{2A8A}\u{2A88}\u{22E7}\u{1D558}\
\u{210A}\u{2A8E}\u{2A90}\u{2AA7}\u{2A7A}\u{22D7}\u{2995}\u{2A7C}\u{2978}\u{2269}\u{FE00}\u{044A}\
\u{2948}\u{21AD}\u{210F}\u{0125}\u{2665}\u{2026}\u{22B9}\u{1D525}\u{2925}\u{2926}\u{21FF}\u{223B}\
\u{21A9}\u{21AA}\u{1D559}\u{2015}\u{1D4BD}\u{0127}\u{2043}\u{00ED}\u{00EE}\u{0438}\u{0435}\u{00A1}\
\u{1D526}\u{00EC}\u{2A0C}\u{222D}\u{29DC}\u{2129}\u{0133}\u{012B}\u{0131}\u{22B7}\u{01B5}\u{2105}\
\u{221E}\u{29DD}\u{22BA}\u{2A17}\u{2A3C}\u{0451}\u{012F}\u{1D55A}\u{03B9}\u{00BF}\u{1D4BE}\u{22F9}\
\u{22F5}\u{22F4}\u{22F3}\u{0129}\u{0456}\u{00EF}\u{0135}\u{0439}\u{1D527}\u{0237}\u{1D55B}\u{1D4BF}\
\u{0458}\u{0454}\u{03BA}\u{03F0}\u{0137}\u{043A}\u{1D528}\u{0138}\u{0445}\u{045C}\u{1D55C}\u{1D4C0}\
\u{291B}\u{290E}\u{2A8B}\u{2962}\u{013A}\u{29B4}\u{03BB}\u{2991}\u{2A85}\u{00AB}\u{291F}\u{291D}\
\u{21AB}\u{2939}\u{2973}\u{21A2}\u{2AAB}\u{2919}\u{2AAD}\u{2AAD}\u{FE00}\u{290C}\u{2772}{[\u{298B}\
\u{298F}\u{298D}\u{013E}\u{013C}\u{043B}\u{2936}\u{2967}\u{294B}\u{21B2}\u{2264}\u{21C7}\u{22CB}\
\u{2AA8}\u{2A7F}\u{2A81}\u{2A83}\u{22DA}\u{FE00}\u{2A93}\u{22D6}\u{297C}\u{1D529}\u{2A91}\u{296A}\
\u{2584}\u{0459}\u{296B}\u{25FA}\u{0140}\u{23B0}\u{2268}\u{2A89}\u{2A87}\u{22E6}\u{27EC}\u{21FD}\
\u{27FC}\u{21AC}\u{2985}\u{1D55D}\u{2A2D}\u{2A34}\u{2217}\u{25CA}(\u{2993}\u{296D}\u{200E}\u{22BF}\
\u{2039}\u{1D4C1}\u{2A8D}\u{2A8F}\u{201A}\u{0142}\u{2AA6}\u{2A79}\u{22C9}\u{2976}\u{2A7B}\u{2996}\
\u{25C3}\u{294A}\u{2966}\u{2268}\u{FE00}\u{223A}\u{00AF}\u{2642}\u{2720}\u{25AE}\u{2A29}\u{043C}\
\u{2014}\u{1D52A}\u{2127}\u{00B5}\u{2AF0}\u{2212}\u{2A2A}\u{2ADB}\u{22A7}\u{1D55E}\u{1D4C2}\u{03BC}\
\u{22B8}\u{22D9}\u{0338}\u{226B}\u{20D2}\u{21CD}\u{21CE}\u{22D8}\u{0338}\u{226A}\u{20D2}\u{21CF}\
\u{22AF}\u{22AE}\u{0144}\u{2220}\u{20D2}\u{2A70}\u{0338}\u{224B}\u{0338}\u{0149}\u{266E}\u{2A43}\
\u{0148}\u{0146}\u{2A6D}\u{0338}\u{2A42}\u{043D}\u{2013}\u{21D7}\u{2924}\u{2250}\u{0338}\u{2928}\
\u{1D52B}\u{21AE}\u{2AF2}\u{22FC}\u{22FA}\u{045A}\u{2266}\u{0338}\u{219A}\u{2025}\u{1D55F}\u{00AC}\
\u{22F9}\u{0338}\u{22F5}\u{0338}\u{22F7}\u{22F6}\u{22FE}\u{22FD}\u{2AFD}\u{20E5}\u{2202}\u{0338}\
\u{2A14}\u{219B}\u{2933}\u{0338}\u{219D}\u{0338}\u{1D4C3}\u{2284}\u{2AC5}\u{0338}\u{2285}\u{2AC6}\
\u{0338}\u{00F1}\u{03BD}#\u{2116}\u{2007}\u{22AD}\u{2904}\u{224D}\u{20D2}\u{22AC}\u{2265}\u{20D2}>\
\u{20D2}\u{29DE}\u{2902}\u{2264}\u{20D2}<\u{20D2}\u{22B4}\u{20D2}\u{2903}\u{22B5}\u{20D2}\u{223C}\
\u{20D2}\u{21D6}\u{2923}\u{2927}\u{00F3}\u{00F4}\u{043E}\u{0151}\u{2A38}\u{29BC}\u{0153}\u{29BF}\
\u{1D52C}\u{02DB}\u{00F2}\u{29C1}\u{29B5}\u{29BE}\u{29BB}\u{29C0}\u{014D}\u{03C9}\u{03BF}\u{29B6}\
\u{1D560}\u{29B7}\u{29B9}\u{2228}\u{2A5D}\u{2134}\u{00AA}\u{00BA}\u{22B6}\u{2A56}\u{2A57}\u{2A5B}\
\u{00F8}\u{2298}\u{00F5}\u{2A36}\u{00F6}\u{233D}\u{00B6}\u{2AF3}\u{2AFD}\u{043F}%.\u{2030}\u{2031}\
\u{1D52D}\u{03C6}\u{03D5}\u{260E}\u{03C0}\u{03D6}\u{210E}+\u{2A23}\u{2A22}\u{2A25}\u{2A72}\u{2A26}\
\u{2A27}\u{2A15}\u{1D561}\u{00A3}\u{2AB3}\u{2AB7}\u{2AB9}\u{2AB5}\u{22E8}\u{2032}\u{232E}\u{2312}\
\u{2313}\u{22B0}\u{1D4C5}\u{03C8}\u{2008}\u{1D52E}\u{1D562}\u{2057}\u{1D4C6}\u{2A16}?\u{291C}\
\u{2964}\u{223D}\u{0331}\u{0155}\u{29B3}\u{2992}\u{29A5}\u{00BB}\u{2975}\u{2920}\u{2933}\u{291E}\
\u{2945}\u{2974}\u{21A3}\u{219D}\u{291A}\u{2236}\u{2773}}]\u{298C}\u{298E}\u{2990}\u{0159}\u{0157}\
\u{0440}\u{2937}\u{2969}\u{21B3}\u{25AD}\u{297D}\u{1D52F}\u{296C}\u{03C1}\u{03F1}\u{21C9}\u{22CC}\
\u{02DA}\u{200F}\u{23B1}\u{2AEE}\u{27ED}\u{21FE}\u{2986}\u{1D563}\u{2A2E}\u{2A35})\u{2994}\u{2A12}\
\u{203A}\u{1D4C7}\u{22CA}\u{25B9}\u{29CE}\u{2968}\u{211E}\u{015B}\u{2AB4}\u{2AB8}\u{0161}\u{015F}\
\u{015D}\u{2AB6}\u{2ABA}\u{22E9}\u{2A13}\u{0441}\u{22C5}\u{2A66}\u{21D8}\u{00A7};\u{2929}\u{2736}\
\u{1D530}\u{266F}\u{0449}\u{0448}\u{00AD}\u{03C3}\u{03C2}\u{2A6A}\u{2A9E}\u{2AA0}\u{2A9D}\u{2A9F}\
\u{2246}\u{2A24}\u{2972}\u{2A33}\u{29E4}\u{2323}\u{2AAA}\u{2AAC}\u{2AAC}\u{FE00}\u{044C}/\u{29C4}\
\u{233F}\u{1D564}\u{2660}\u{2293}\u{FE00}\u{2294}\u{FE00}\u{1D4C8}\u{2606}\u{2282}\u{2AC5}\u{2ABD}\
\u{2AC3}\u{2AC1}\u{2ACB}\u{228A}\u{2ABF}\u{2979}\u{2AC7}\u{2AD5}\u{2AD3}\u{266A}\u{00B9}\u{00B2}\
\u{00B3}\u{2AC6}\u{2ABE}\u{2AD8}\u{2AC4}\u{27C9}\u{2AD7}\u{297B}\u{2AC2}\u{2ACC}\u{228B}\u{2AC0}\
\u{2AC8}\u{2AD4}\u{2AD6}\u{21D9}\u{292A}\u{00DF}\u{2316}\u{03C4}\u{0165}\u{0163}\u{0442}\u{2315}\
\u{1D531}\u{03B8}\u{03D1}\u{00FE}\u{00D7}\u{2A31}\u{2A30}\u{2336}\u{2AF1}\u{1D565}\u{2ADA}\u{2034}\
\u{25B5}\u{225C}\u{25EC}\u{2A3A}\u{2A39}\u{29CD}\u{2A3B}\u{23E2}\u{1D4C9}\u{0446}\u{045B}\u{0167}\
\u{2963}\u{00FA}\u{045E}\u{016D}\u{00FB}\u{0443}\u{0171}\u{297E}\u{1D532}\u{00F9}\u{2580}\u{231C}\
\u{230F}\u{25F8}\u{016B}\u{0173}\u{1D566}\u{03C5}\u{21C8}\u{231D}\u{230E}\u{016F}\u{25F9}\u{1D4CA}\
\u{22F0}\u{0169}\u{00FC}\u{29A7}\u{2AE8}\u{2AE9}\u{299C}\u{228A}\u{FE00}\u{2ACB}\u{FE00}\u{228B}\
\u{FE00}\u{2ACC}\u{FE00}\u{0432}\u{22BB}\u{225A}\u{22EE}\u{1D533}\u{1D567}\u{1D4CB}\u{299A}\u{0175}\
\u{2A5F}\u{2259}\u{2118}\u{1D534}\u{1D568}\u{1D4CC}\u{1D535}\u{03BE}\u{22FB}\u{1D569}\u{1D4CD}\
\u{00FD}\u{044F}\u{0177}\u{044B}\u{00A5}\u{1D536}\u{0457}\u{1D56A}\u{1D4CE}\u{044E}\u{00FF}\u{017A}\
\u{017E}\u{0437}\u{017C}\u{03B6}\u{1D537}\u{0436}\u{21DD}\u{1D56B}\u{1D4CF}\u{200D}\u{200C}";

static VAL_SPANS: [u16; ENTITY_COUNT] = [
    8192, 2, 8195, 8197, 8199, 8201, 24587, 8207, 8209, 8211, 16405, 8216, 24602, 16414, 8225,
    24611, 16423, 8234, 8236, 16430, 16433, 16436, 8247, 16441, 16444, 8255, 24641, 24645, 8265,
    16444, 16459, 8270, 8272, 8274, 16468, 16471, 16474, 8285, 8287, 8289, 16483, 8294, 8296, 8298,
    16474, 8300, 16494, 16497, 16500, 16503, 16506, 16509, 16512, 16515, 16518, 16521, 16524, 16527,
    16530, 16533, 16536, 16539, 24734, 16546, 16549, 16471, 16552, 8363, 8365, 8367, 16561, 16564,
    16567, 8378, 8380, 16574, 8385, 24771, 8391, 8393, 8395, 205, 8398, 16592, 16595, 24790, 8410,
    16604, 16607, 16524, 8410, 16610, 16613, 16616, 16567, 16619, 16622, 16625, 16628, 16631, 16634,
    16637, 16640, 16643, 16646, 16649, 8460, 16654, 16657, 16660, 16663, 16666, 16669, 16672, 16675,
    16678, 16610, 24873, 8493, 8495, 8497, 8499, 8501, 8503, 8505, 8507, 24893, 8513, 16707, 8518,
    16712, 16715, 8526, 24912, 8532, 16726, 16729, 16732, 16735, 16738, 8549, 8551, 16745, 16748,
    8559, 24945, 16757, 16760, 24955, 16767, 16770, 16770, 8581, 391, 8584, 8586, 8588, 8590, 8592,
    8594, 8596, 24982, 16794, 24989, 16801, 16804, 16807, 16810, 16813, 16816, 16819, 25014, 16826,
    8637, 8639, 449, 8642, 16836, 16839, 16842, 16845, 16839, 8656, 16459, 16850, 8661, 8663, 8665,
    8667, 8669, 8671, 8673, 16867, 8678, 16867, 8680, 16874, 16628, 16877, 16880, 16883, 16886,
    16889, 8700, 25086, 8706, 16900, 8711, 8713, 8715, 8717, 8719, 25105, 25109, 25113, 8733, 8735,
    8737, 8739, 8741, 8743, 8745, 25131, 25135, 25139, 8759, 569, 8762, 8764, 16958, 16961, 16964,
    8775, 8777, 8779, 16973, 16976, 16979, 16982, 16985, 16988, 16991, 16994, 16997, 17000, 17003,
    17006, 17009, 17012, 17015, 17018, 17021, 17024, 17027, 17030, 17033, 17036, 17039, 17042,
    16613, 16616, 17045, 17048, 17051, 17054, 17057, 17060, 25255, 17067, 17070, 8881, 17075, 17078,
    17081, 16619, 16622, 16625, 25276, 17088, 17091, 16961, 17094, 8905, 17099, 17102, 8913, 17107,
    17110, 25305, 17117, 25312, 17110, 8932, 8934, 8936, 8938, 8940, 8942, 17136, 17136, 17136,
    17136, 16826, 17099, 755, 25332, 17144, 8955, 17149, 17152, 17155, 17158, 17161, 17164, 17167,
    33554, 17175, 17178, 17181, 33568, 33573, 17194, 33581, 17202, 33589, 33594, 17215, 33602,
    17223, 17226, 17229, 17232, 33619, 33624, 17245, 33632, 33637, 17258, 33645, 17266, 17269,
    17272, 33659, 17280, 33667, 17288, 33675, 17296, 41875, 17305, 17308, 33695, 17316, 33703,
    41900, 17330, 17333, 17336, 17339, 17342, 17345, 25540, 9160, 9162, 9164, 9166, 9168, 9170,
    9172, 25558, 9178, 9180, 9182, 9184, 25570, 17382, 17385, 17388, 25583, 9203, 9205, 17399, 9210,
    17404, 17407, 17410, 17413, 17416, 9227, 25613, 9233, 9235, 9237, 16836, 17431, 17434, 17437,
    17440, 17443, 17446, 17449, 17452, 16515, 17455, 25650, 9270, 1080, 25657, 17469, 25664, 17476,
    9287, 9289, 17483, 17486, 17489, 9300, 9302, 9304, 17498, 17501, 17504, 17507, 17498, 9318,
    17512, 17515, 17518, 17521, 17524, 17527, 17530, 17533, 17536, 17539, 17542, 17545, 17548,
    17551, 17554, 17557, 17560, 17563, 17566, 17569, 17572, 17575, 16628, 17578, 17581, 17584,
    17587, 17590, 17593, 9404, 9406, 9408, 9410, 17604, 9415, 9417, 9419, 9421, 25807, 16643, 16976,
    17515, 17619, 9430, 17624, 25819, 17631, 17634, 17637, 17640, 17643, 17646, 17649, 17652, 25847,
    17659, 17662, 17662, 17665, 17668, 17671, 17674, 17677, 17501, 17680, 17683, 17686, 17689,
    17683, 9500, 17694, 9505, 9507, 1317, 9510, 9512, 9514, 9516, 25902, 17714, 9525, 42295, 17725,
    17728, 17731, 17734, 17737, 25932, 17744, 25939, 9559, 9561, 17755, 17758, 9569, 9571, 9573,
    9575, 9577, 25963, 9583, 9585, 1395, 17780, 17783, 17786, 17789, 17792, 9603, 25989, 17619,
    17801, 17804, 17807, 17810, 17813, 17816, 16634, 16637, 17819, 17822, 9633, 9635, 9637, 26023,
    9643, 9645, 17839, 17842, 9653, 17847, 17850, 17853, 17856, 17856, 17859, 1478, 17863, 17866,
    17869, 26064, 26068, 26072, 17884, 9695, 17889, 26084, 26088, 26092, 26096, 9716, 26102, 26106,
    9726, 9728, 9730, 9732, 9734, 9736, 26122, 26126, 26130, 9750, 9752, 9754, 9756, 9758, 9760,
    17136, 9762, 17956, 17959, 26154, 9774, 9776, 17970, 34357, 17978, 9789, 8391, 9791, 9793,
    16414, 26179, 9799, 17993, 17993, 9804, 9806, 18000, 2, 18003, 18006, 18009, 18012, 18015,
    18018, 18021, 18018, 18024, 18027, 18030, 18033, 18036, 18039, 18042, 18045, 18048, 18051,
    18054, 18057, 18060, 8225, 18063, 9874, 26260, 17737, 18072, 18075, 18078, 18081, 1700, 17737,
    18078, 9893, 26279, 1707, 17737, 16549, 9900, 9902, 16536, 18096, 18099, 18102, 9913, 18107,
    18110, 18113, 18116, 18119, 18119, 17783, 18122, 18102, 9933, 18127, 16441, 16441, 18130, 9913,
    16444, 9941, 18135, 18138, 26333, 16883, 18145, 17789, 18148, 18151, 18154, 18157, 18160, 18163,
    18166, 18169, 17853, 17889, 18172, 18175, 16760, 18178, 18181, 18184, 18187, 18190, 18193,
    18196, 18199, 18202, 26397, 42785, 18215, 26410, 17813, 17813, 18222, 18225, 18228, 18231,
    18234, 18237, 18240, 18243, 18246, 18249, 18252, 18255, 18258, 18261, 18264, 18267, 18270,
    18273, 18276, 18279, 18282, 18285, 18288, 18291, 18294, 18297, 16845, 18300, 18303, 18306,
    18309, 18312, 18315, 18318, 18321, 18324, 18327, 18330, 18333, 18336, 18339, 18342, 18345,
    18348, 18351, 18107, 8265, 10162, 26548, 18360, 18110, 18113, 1979, 18364, 18367, 18370, 18370,
    16459, 18373, 16850, 16850, 10184, 18378, 18381, 18384, 18387, 18390, 18393, 42972, 18402, 8639,
    18405, 10216, 10218, 10220, 18414, 18417, 10228, 8296, 18422, 10233, 8298, 26619, 10239, 18433,
    18433, 10244, 18438, 18441, 10252, 18446, 18449, 18452, 9287, 18455, 18458, 18461, 18464, 18446,
    18467, 18470, 18473, 18476, 18476, 2095, 16423, 16423, 2096, 2097, 18482, 17624, 18482, 16530,
    17734, 18485, 16527, 26680, 16533, 8272, 18492, 18495, 18498, 26693, 18505, 18508, 18511, 18514,
    18517, 18520, 18523, 18526, 18529, 18532, 18535, 18538, 18541, 18544, 18547, 18550, 18553,
    43132, 18562, 18565, 18526, 18529, 18568, 18571, 10382, 18532, 18562, 18568, 18571, 16506,
    18576, 18579, 16610, 18582, 18585, 18588, 16643, 18591, 17009, 18594, 8395, 10405, 10407, 16595,
    16561, 18601, 18604, 10415, 10417, 18611, 18614, 26809, 16994, 17533, 16592, 16592, 18621,
    18621, 8410, 10432, 18626, 10437, 10437, 18631, 18631, 10442, 18636, 18639, 2258, 26835, 8393,
    16607, 18647, 18650, 18653, 18656, 16436, 16643, 18601, 16994, 17533, 17476, 18659, 18662,
    26857, 10477, 18671, 10482, 18676, 18679, 18181, 16649, 17507, 18682, 10493, 18687, 18604,
    18647, 10498, 18692, 10503, 18697, 10508, 18702, 10513, 10515, 16748, 18709, 26904, 18716,
    10527, 18721, 18724, 18727, 18730, 18733, 18736, 18739, 10550, 18744, 18744, 18744, 18747,
    18750, 18753, 10564, 18758, 10569, 26955, 18767, 18770, 18773, 10584, 10584, 10586, 18697,
    18702, 16729, 18721, 18736, 2396, 18781, 16521, 18784, 18787, 18790, 18793, 18796, 16607, 16729,
    10607, 10609, 10611, 18805, 2424, 16745, 16735, 16748, 18709, 10617, 18811, 18814, 18817, 18820,
    27015, 18827, 10638, 18832, 18835, 18838, 10649, 27035, 16767, 18847, 18850, 18853, 10664,
    18858, 10669, 18863, 18866, 18869, 18872, 18875, 10686, 18880, 18883, 18886, 18889, 18892,
    18895, 18898, 18901, 27096, 16807, 18908, 10719, 10721, 10432, 18915, 10726, 10728, 10730,
    10732, 16801, 16804, 16801, 16807, 16816, 16816, 18926, 18929, 18932, 18935, 43514, 18944,
    27139, 16826, 16794, 18951, 10762, 16813, 18956, 18959, 18962, 18965, 18968, 18968, 18971,
    18971, 18965, 18974, 27169, 205, 18981, 16819, 18984, 18987, 391, 18990, 18993, 18996, 18999,
    19002, 18915, 19005, 18996, 16804, 18908, 16813, 16819, 43584, 43584, 16616, 17869, 10664,
    16839, 10822, 17003, 19016, 19019, 19022, 10833, 19027, 19027, 19030, 19033, 27228, 19040,
    19043, 19046, 19049, 19052, 19055, 27250, 19062, 27257, 19022, 10877, 19071, 18591, 10882,
    16886, 10884, 10886, 10888, 10890, 16616, 27276, 10896, 16874, 19090, 19093, 19096, 19099,
    10910, 10912, 16867, 16900, 16867, 10914, 19108, 10919, 16707, 19113, 19116, 19119, 10914,
    16880, 19122, 17959, 19122, 19125, 19128, 10939, 10941, 27327, 10947, 19128, 10949, 27335,
    16707, 19147, 19150, 19153, 19156, 16707, 16889, 10967, 10969, 10971, 10973, 10975, 27361,
    10981, 27367, 27371, 10991, 10993, 10995, 10997, 10999, 11001, 27387, 11007, 11009, 11011,
    27397, 27401, 17070, 16613, 19213, 19216, 17048, 19219, 19222, 11033, 19227, 16961, 11038,
    16973, 19232, 16973, 19235, 11046, 16976, 16979, 19240, 19243, 19052, 19246, 19249, 19252,
    19255, 19258, 19261, 19264, 43843, 19273, 19276, 2895, 2896, 19281, 19284, 19287, 11098, 11100,
    16985, 2895, 11102, 19296, 17382, 18127, 19299, 19302, 19305, 19308, 16976, 19255, 16660, 17039,
    19311, 17003, 16982, 17504, 19019, 19314, 17045, 19308, 17048, 17057, 17057, 19317, 19320,
    19323, 19326, 43905, 19335, 19235, 19338, 17045, 19219, 17051, 17060, 19341, 17000, 27536,
    17051, 19348, 16660, 17039, 19351, 19354, 11165, 17099, 19311, 18636, 19359, 19362, 11173,
    19367, 19367, 19370, 19373, 19373, 19376, 19376, 19370, 19379, 19382, 19385, 16988, 17075,
    17078, 19388, 17081, 19246, 19391, 19394, 27589, 19401, 19404, 19407, 1395, 19410, 19410, 18175,
    3029, 19414, 16982, 18659, 17504, 19417, 19420, 19423, 19426, 27621, 17094, 17060, 19433, 19436,
    2896, 17385, 19439, 11250, 569, 19444, 19447, 19338, 19314, 19450, 19453, 19456, 19459, 19462,
    17024, 18184, 19465, 19468, 44047, 44047, 19477, 11288, 19482, 19485, 19485, 17545, 17545,
    16678, 17012, 17816, 19488, 19491, 11302, 19496, 18024, 27691, 19503, 11314, 17859, 1707, 19508,
    8298, 19511, 18312, 18650, 19514, 19517, 19030, 17117, 19520, 27715, 17117, 27719, 17970, 11339,
    19533, 19533, 35920, 44117, 33573, 19547, 19550, 35937, 44134, 33619, 19564, 19567, 19570,
    16574, 11381, 44151, 17342, 35965, 35970, 11399, 17342, 19593, 19593, 17149, 8955, 33589, 33594,
    19596, 11407, 11409, 17339, 35987, 19608, 11419, 19613, 17167, 19616, 19619, 17822, 17822,
    36006, 17155, 19627, 33554, 17175, 17175, 27822, 33568, 17181, 17181, 33568, 33581, 33581,
    17202, 17178, 17178, 19550, 19634, 19637, 17501, 19640, 19643, 17501, 11454, 19547, 36032,
    19653, 19656, 17229, 19653, 19634, 17229, 36032, 33624, 33624, 17226, 17245, 17226, 17215,
    17223, 17345, 27851, 11471, 17164, 36049, 36054, 17164, 19675, 19678, 17269, 17269, 19681,
    19684, 17161, 17161, 44263, 36077, 19698, 17258, 17266, 33645, 17258, 33645, 19564, 19701,
    36088, 36093, 19701, 17272, 17280, 17308, 17316, 33695, 27906, 17345, 17161, 17333, 17336,
    17336, 17345, 17161, 17288, 17296, 19718, 36105, 17305, 41875, 17305, 36105, 17308, 33695,
    19726, 36113, 17330, 41900, 17330, 36113, 17194, 11542, 17232, 17215, 17223, 17272, 17280,
    11544, 3354, 19739, 19742, 19745, 19748, 44327, 19757, 44336, 27958, 19770, 19773, 44352, 27974,
    44362, 19792, 44371, 44377, 19807, 19810, 17819, 17819, 19813, 18455, 11624, 18458, 18461,
    11626, 11628, 18464, 11630, 19824, 16494, 19827, 11638, 19832, 28027, 11647, 11649, 19843,
    19846, 9182, 16527, 18449, 19849, 19852, 17404, 19855, 11666, 11668, 11670, 19864, 16497, 28059,
    19871, 19874, 16500, 19877, 18452, 19880, 19883, 19883, 11694, 11696, 19890, 19893, 19896,
    19899, 19883, 11710, 19904, 11715, 16503, 19909, 11720, 19914, 16640, 11725, 16640, 19919,
    19922, 17416, 11733, 3543, 3544, 19929, 17813, 19932, 28127, 11747, 11749, 17110, 19943, 11754,
    18847, 11756, 19022, 19950, 19022, 3569, 19954, 18315, 19957, 18653, 19960, 19963, 9237, 19966,
    19969, 9237, 19972, 28167, 11787, 17437, 19981, 19984, 17443, 17440, 17437, 19984, 17443, 17440,
    19987, 19990, 19993, 17446, 19996, 17431, 19990, 19987, 19993, 17452, 19999, 20002, 20005,
    17455, 17455, 17446, 20008, 28203, 11823, 20017, 28212, 19090, 28216, 20028, 28223, 16842,
    20035, 3654, 18781, 1080, 17584, 16628, 20039, 18594, 20042, 36429, 11858, 17631, 20052, 17512,
    20055, 20058, 17512, 11869, 17515, 20063, 17518, 20066, 20069, 20072, 19055, 19391, 20075,
    20078, 20081, 20084, 20087, 20090, 17469, 18172, 20093, 3712, 3713, 20098, 20101, 20104, 11915,
    11917, 17524, 3712, 11919, 20113, 20116, 16509, 16509, 20119, 17498, 17587, 17498, 17578, 20122,
    9287, 20125, 17539, 28320, 16669, 17572, 20132, 11943, 11945, 17515, 20081, 16669, 17572, 17521,
    16732, 20139, 20084, 20142, 11953, 18790, 17521, 16732, 20147, 20150, 20150, 20153, 20156,
    20159, 17527, 20162, 28357, 20169, 20172, 3791, 20176, 20179, 20139, 20182, 28377, 17590, 3713,
    16512, 16512, 20142, 20189, 20192, 17557, 18187, 20195, 20198, 20201, 12012, 19439, 17668,
    20206, 20209, 12020, 17674, 17671, 12022, 12024, 20218, 20221, 20224, 20227, 17677, 12038,
    20232, 18656, 20235, 20238, 19040, 17091, 17091, 12049, 3859, 20244, 16430, 16430, 20247, 28442,
    18901, 20254, 12065, 12067, 17859, 16640, 12069, 12071, 12073, 12073, 17728, 20267, 17731,
    17731, 20270, 20273, 20276, 20279, 20282, 20285, 20288, 16976, 16430, 20291, 20294, 17859,
    20297, 20300, 20303, 44882, 12120, 3930, 20315, 20318, 28513, 20325, 20325, 16640, 17637, 44904,
    17652, 44910, 17640, 17643, 17640, 17643, 17646, 17649, 17646, 17649, 17634, 17634, 16760,
    16760, 17515, 28532, 16430, 20297, 17659, 20344, 18160, 10586, 11749, 11288, 20347, 20350,
    20353, 17665, 20356, 20359, 20362, 20365, 20368, 20371, 20347, 17665, 20350, 20365, 20362,
    20374, 20377, 20380, 17668, 20209, 17674, 17671, 20221, 20218, 20224, 17677, 17680, 20383,
    17686, 12194, 12196, 12198, 20392, 20395, 20398, 17689, 20401, 20404, 20407, 20410, 20413,
    20416, 20419, 20422, 17686, 17689, 20392, 20419, 20416, 20425, 20428, 20431, 20434, 19043,
    17088, 17088, 20437, 12248, 20442, 12253, 17410, 12255, 12257, 12259, 17744, 20453, 28648,
    17714, 17714, 12268, 12270, 12270, 17737, 17728, 17725, 17737, 17728, 12272, 8398, 12274, 18318,
    20468, 20471, 19093, 19627, 16675, 20474, 20477, 28672, 20484, 20244, 20487, 17694, 20490,
    18679, 19462, 17024, 20493, 20192, 17557, 20496, 20493, 20499, 20502, 20505, 20508, 20511,
    28706, 12326, 12328, 12330, 18138, 16964, 17486, 16634, 20524, 12335, 17619, 12337, 12339,
    12341, 12343, 17804, 12345, 17810, 20539, 28734, 12354, 17033, 17566, 20548, 20551, 20551,
    20554, 20557, 12368, 8410, 12370, 28756, 17619, 17807, 17033, 17566, 17792, 12376, 9633, 12376,
    20570, 20573, 20573, 20576, 12387, 20581, 28776, 20588, 12399, 20490, 18178, 20570, 12401,
    20595, 16637, 20598, 20601, 16631, 20604, 10586, 10997, 18744, 11749, 11756, 17455, 17807,
    11945, 12073, 45183, 45189, 45195, 45201, 12270, 17018, 17551, 12439, 17542, 19877, 20633,
    20636, 20639, 1478, 1478, 28834, 17018, 41875, 41900, 28838, 17455, 17551, 28842, 45189, 45183,
    45201, 45195, 20654, 12465, 20659, 18003, 20662, 20665, 28860, 28864, 20665, 17866, 17866,
    28868, 16883, 18145, 17789, 18163, 28872, 16622, 17078, 12492, 16619, 17075, 19388, 20686,
    18148, 28881, 18151, 18154, 16625, 17081, 28885, 18157, 18169, 18166, 17853, 17889, 12505,
    12507, 12509, 12511, 12513, 28899, 12519, 28905, 28909, 12529, 12531, 12533, 12535, 12537,
    12539, 17956, 12541, 28927, 12547, 20741, 28936, 28940, 20752, 20755,
];
